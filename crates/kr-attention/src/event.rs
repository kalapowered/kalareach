//! The typed events the attention engine runs from.
//!
//! Section 25 says the engine runs locally from typed events. These are those events: one enum,
//! one variant per thing a host observes, each carrying the identity the rule it feeds keys on.
//! Nothing here is a wire type, because nothing outside the host produces one. A client cannot
//! post an attention event, and a terminal cannot print one.
//!
//! # Cursors, and what a gap in them means
//!
//! Every event arrives with the cursor of the retained record it came from. Two things rest on
//! that. The first is idempotence: replaying a record the engine has already consumed changes
//! nothing, which is what makes reconstruction from the retained events safe to run twice. The
//! second is honesty about what is missing. A jump in the sequence means the records between the
//! two were evicted, and section 24 is explicit that a gap is not an inferred approval or
//! completion: the engine records the gap, marks what the missing range could have resolved as
//! uncertain, and leaves it in the inbox.
//!
//! # Whose source
//!
//! The store is the environment's, and every session keeps retained sources of its own with its
//! own numbering: sequence nine of one session's question ledger says nothing about the same
//! number in another's. So a cursor names its [`Origin`] - a session, or the environment itself -
//! beside the source and the sequence, and everything consumed, and every gap, is kept per origin.
//!
//! # A source whose numbering has holes by design
//!
//! Most sources number every record, so a jump is a range retention took. The workflow journal's
//! outbox does not: it interleaves the attention records with the run events other consumers read,
//! and the attention store reads only its own types. A jump there is the other records, and the
//! only gap such a source has is the one its consumer reports.

use kr_protocol::attention::{AttentionAutomationSubject, AttentionSource};
use kr_protocol::ids::{
    AgentTurnId, ApprovalRequestId, ChangeSetId, GrantId, PluginId, QuestionId, SessionId,
    WorkflowRunId,
};
use kr_protocol::scalars::TimestampMs;

use crate::time::Anchor;

/// Whose retained source a record came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Origin {
    /// The environment itself: its workflow journal and anything else no session owns.
    Environment,
    /// One session's own retained sources.
    Session(SessionId),
}

impl Origin {
    /// Returns the session this origin is, when it is one.
    #[must_use]
    pub const fn session(&self) -> Option<SessionId> {
        match self {
            Self::Environment => None,
            Self::Session(session_id) => Some(*session_id),
        }
    }

    /// Returns the origin a session, or its absence, names.
    #[must_use]
    pub const fn of(session_id: Option<SessionId>) -> Self {
        match session_id {
            Some(session_id) => Self::Session(session_id),
            None => Self::Environment,
        }
    }
}

/// The environment's own name, or the session's identifier.
impl core::fmt::Display for Origin {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Environment => formatter.write_str("environment"),
            Self::Session(session_id) => write!(formatter, "{session_id}"),
        }
    }
}

/// Whether a jump in a source's sequence is a range retention took.
///
/// It is, for every source that numbers each of its records. It is not for the workflow journal's
/// outbox, which numbers every event it holds and hands the attention store only its own types, nor
/// for the host's record of its authority feed, which numbers a notice by the order the host
/// recorded it in and leaves a gap where a notice was superseded before it was given.
#[must_use]
pub const fn numbers_every_record(source: AttentionSource) -> bool {
    !matches!(
        source,
        AttentionSource::Automation | AttentionSource::Authority
    )
}

/// Where one event sat in its retained source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventCursor {
    /// Whose source it is.
    pub origin: Origin,
    /// The retained source.
    pub source: AttentionSource,
    /// The sequence within it. Sequences start at one; nought is never a record.
    pub sequence: u64,
}

impl EventCursor {
    /// Builds a cursor into one of the environment's own sources.
    #[must_use]
    pub const fn new(source: AttentionSource, sequence: u64) -> Self {
        Self {
            origin: Origin::Environment,
            source,
            sequence,
        }
    }

    /// Builds a cursor into one session's own source.
    #[must_use]
    pub const fn in_session(session_id: SessionId, source: AttentionSource, sequence: u64) -> Self {
        Self {
            origin: Origin::Session(session_id),
            source,
            sequence,
        }
    }
}

/// The number of bytes in a [`Fingerprint`].
pub const FINGERPRINT_BYTES: usize = 32;

/// A keyed digest of a record's subject, made by the record's owner.
///
/// Some rules key on content: two notices without an identifier are the same condition when they
/// say the same thing. The text itself cannot be what the key is derived from, because a record's
/// text is not always served - privacy mode withholds it - and an item's identity must not change
/// with whether it was. So the session that holds the record digests its subject under a secret of
/// its own and hands over the digest whether or not the text comes with it. The store derives the
/// item's key from the digest under its own secret, so neither step lets a reader try guesses.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fingerprint([u8; FINGERPRINT_BYTES]);

impl Fingerprint {
    /// Builds a fingerprint from its bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; FINGERPRINT_BYTES]) -> Self {
        Self(bytes)
    }

    /// Returns its bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; FINGERPRINT_BYTES] {
        &self.0
    }

    /// Returns it as lowercase hexadecimal.
    #[must_use]
    pub fn to_hex(&self) -> String {
        use core::fmt::Write as _;
        let mut text = String::with_capacity(FINGERPRINT_BYTES * 2);
        for byte in &self.0 {
            write!(text, "{byte:02x}").expect("writing to a string cannot fail");
        }
        text
    }
}

impl core::fmt::Debug for Fingerprint {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("Fingerprint(..)")
    }
}

/// What an application asked for with an `OSC 9`, `OSC 99` or `OSC 777` sequence.
///
/// It is a notice, not a fact. Any process writing to the terminal can emit one, including one the
/// person did not start, so nothing here is evidence of anything and none of it can become an
/// approval resource.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplicationNotice {
    /// The application's own identifier for the notification, when it gave one.
    ///
    /// It groups the parts of one notification, so it is what the engine keys on when present. A
    /// notice with no identifier is keyed on its own text instead.
    pub id: Option<String>,
    /// The title, when the sequence carried one.
    pub title: Option<String>,
    /// The body.
    pub body: String,
    /// Whether an attachment held the input lease when the sequence arrived.
    ///
    /// Section 8 sends a side effect to the lease holder. With no lease holder there is nobody to
    /// send it to, and section 25 routes it through the owner's configured notification policy and
    /// retains it in Attention.
    pub lease_held: bool,
    /// The record owner's keyed digest of what the notice says, when it has the record's content.
    ///
    /// A notice with an identifier is keyed on that. One without is keyed on this, so two notices
    /// that say the same thing are one condition whether or not their text was served. A notice
    /// with neither is keyed on the record it came from.
    pub fingerprint: Option<Fingerprint>,
}

/// What one typed event says happened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventKind {
    /// A retained record the host consumed that no rule covers.
    ///
    /// The retained sources carry more than the attention engine has rules for. Without a way to
    /// say "I read this and it was nothing", the cursor would stay behind and the next record the
    /// engine does have a rule for would look like a gap. This is that way.
    Observed,
    /// An approval is waiting for a decision: an upstream agent asked for one, or the session's
    /// broker has interpreted a request into one a person can answer.
    ApprovalRequested {
        /// The request.
        request_id: ApprovalRequestId,
        /// The session it belongs to.
        session_id: SessionId,
        /// One line naming what is being approved.
        summary: String,
    },
    /// An approval request was answered, withdrawn or expired.
    ApprovalResolved {
        /// The request.
        request_id: ApprovalRequestId,
        /// The session it belonged to.
        ///
        /// A request identifier is the connector's own or the broker's identifier of the pending
        /// resource, and is not unique across sessions, so the request is named by both.
        session_id: SessionId,
    },
    /// A question became pending.
    QuestionPending {
        /// The question.
        question_id: QuestionId,
        /// The session it belongs to.
        session_id: SessionId,
        /// Whether the worker admitted the source that created it.
        ///
        /// Section 25's idle reminder counts from a *verified* pending request. An unverified
        /// source never becomes attention work at all: it is a claim, and a claim that waits five
        /// minutes is still a claim.
        verified: bool,
        /// When it became pending, which is where the idle interval counts from.
        pending_since_ms: TimestampMs,
        /// Where [`EventKind::QuestionPending::pending_since_ms`] sits on the continuous clock.
        ///
        /// It is asked about separately from [`SourceEvent::at_anchor`] because it is a different
        /// moment: a request can become pending long before the record of it is written. Without
        /// it the five-minute reminder counts from where the engine read the record, which is
        /// late; with one from the boot the engine is reading in, from where the request actually
        /// started waiting. An anchor from any other boot measures nothing, like any other.
        pending_since_anchor: Option<Anchor>,
        /// One line naming what is being asked.
        summary: String,
    },
    /// A program of a session offered the owner's phone one item, and the worker keeps it.
    ///
    /// The event names the item and nothing of it: no text and no address. A phone that may be
    /// shown items reads the item by its identifier through the gated read. It ends as a question
    /// does, by [`EventKind::QuestionResolved`].
    ItemPending {
        /// The item, which is a question of the quiet kind.
        question_id: QuestionId,
        /// The session it belongs to.
        session_id: SessionId,
    },
    /// A question reached a terminal state.
    QuestionResolved {
        /// The question.
        question_id: QuestionId,
        /// The session it belonged to.
        ///
        /// It travels with the resolution rather than being looked up, because the reminder
        /// record the engine keeps for a request is a working set with a bound of its own. A
        /// question answered after its record left it is still a change since somebody's last
        /// visit, and only the event still knows whose session it was.
        session_id: SessionId,
        /// Whether a person answered it, as against it being cancelled or expiring.
        answered: bool,
    },
    /// A command finished.
    CommandCompleted {
        /// The session it ran in.
        session_id: SessionId,
        /// What names the command: the shell adapter's own line, or the sequence of the record
        /// that reported it, which stands for the command where the line is not kept. Two
        /// failures are two conditions only if this differs.
        command: String,
        /// Its exit status. Nought raises nothing.
        exit_code: i32,
    },
    /// An agent turn finished and is waiting to be reviewed.
    TurnCompleted {
        /// The session.
        session_id: SessionId,
        /// The turn.
        turn_id: AgentTurnId,
        /// The version of the turn's result that is waiting to be reviewed.
        ///
        /// A turn that runs again produces a later version, and section 14 binds an
        /// acknowledgement to the version it was made against, so a later version is new review
        /// work rather than work an earlier acknowledgement covered.
        version: u64,
        /// The change set the turn captured, and that change set's own version.
        ///
        /// A change set has a version of its own: capturing the same workspace twice in one turn
        /// produces two versions, and a change set captured outside a turn has no turn version to
        /// borrow. Carrying both is what lets a review acknowledgement bind the version it was
        /// actually made against.
        change_set: Option<(ChangeSetId, u64)>,
        /// One line naming what the turn did.
        summary: String,
    },
    /// A change set was captured outside a turn.
    ChangeSetCaptured {
        /// The session it was captured in.
        session_id: SessionId,
        /// The change set.
        change_set_id: ChangeSetId,
        /// Its version.
        version: u64,
        /// One line naming what it holds.
        summary: String,
    },
    /// An adapter failed.
    AdapterFailed {
        /// The adapter.
        plugin_id: PluginId,
        /// The session it was serving, when it was serving one.
        session_id: Option<SessionId>,
        /// What failed.
        detail: String,
    },
    /// An adapter that had failed is serving again.
    AdapterRecovered {
        /// The adapter.
        plugin_id: PluginId,
    },
    /// An agent in a session began to wait for the person, as the worker's record of its hook's
    /// signal says. The event names the agent and carries no text of any caller.
    AgentWaiting {
        /// The session the agent runs in.
        session_id: SessionId,
        /// The foreground program's process identifier.
        pid: u64,
        /// The kernel's start value for that process.
        start_value: u64,
        /// The conversation's digest, as hexadecimal text.
        source: String,
        /// The product the host's own table names for the program, or empty for an unknown one.
        product: String,
    },
    /// An agent that waited no longer does: the wait ended, the turn ended, or the record did.
    /// It ends the wait's item in every case. It ends the finished turn that an earlier signal
    /// raised only where the agent went on, and not where the record ended.
    AgentSettled {
        /// The session the agent runs in.
        session_id: SessionId,
        /// The foreground program's process identifier.
        pid: u64,
        /// The kernel's start value for that process.
        start_value: u64,
        /// The conversation's digest, as hexadecimal text.
        source: String,
        /// Whether the agent went on after its last finished turn: a turn began, or a turn was
        /// cut short, which the worker records only after a turn it counted began. False where the
        /// record ended (the program left the foreground or ended): an agent that exits at once
        /// after its turn has told the person all it will tell, and its finished turn stands.
        went_on: bool,
    },
    /// A person's local input reached a session while an agent in it waited. The wait stands and
    /// stays in the inbox; what ends is its pushes, the first and every repeat, because the person
    /// is at the terminal that shows the prompt. It shows the agent went on, so it also ends the
    /// finished turn that an earlier signal raised in the session.
    AgentAttended {
        /// The session the agent runs in.
        session_id: SessionId,
        /// The foreground program's process identifier.
        pid: u64,
        /// The kernel's start value for that process.
        start_value: u64,
        /// The conversation's digest, as hexadecimal text.
        source: String,
    },
    /// An agent's turn finished, as the worker's record of its hook's signal says, and is waiting
    /// to be reviewed. It is the review rule's event, with one fact more: whether a person is
    /// typing at an attached terminal, in which case the item is raised and no push is sent.
    AgentDone {
        /// The session the agent runs in.
        session_id: SessionId,
        /// The turn.
        turn_id: AgentTurnId,
        /// The version of the turn's result that is waiting to be reviewed.
        version: u64,
        /// Whether a terminal that can give input is attached and a person typed into the session
        /// lately.
        at_terminal: bool,
        /// The product the host's own table names for the program, or empty for an unknown one.
        product: String,
    },
    /// Contact with the host was lost.
    HostContactLost {
        /// What was lost, as the transport named it.
        detail: String,
    },
    /// Contact with the host was restored.
    HostContactRestored,
    /// An application asked for a notification.
    ApplicationNotice {
        /// The session it was printed in.
        session_id: SessionId,
        /// The notice.
        notice: ApplicationNotice,
    },
    /// A workflow revision or a causal chain was paused, by one of its own limits or, for a
    /// revision, by a refusal of its definition at admission.
    AutomationPaused {
        /// What was paused.
        subject: AttentionAutomationSubject,
        /// Why it was paused, as the workflow journal wrote it: the ceiling or limit that was
        /// reached, or the refusal of the definition, in its own words.
        reason: String,
        /// The grant the workflow revision or the chain acts under, when the journal can name one.
        ///
        /// It decides which paired devices may see the item: one whose own grant it is.
        grant_id: Option<GrantId>,
    },
    /// A paused workflow revision runs again.
    AutomationResumed {
        /// What runs again.
        subject: AttentionAutomationSubject,
    },
    /// A workflow run's notice node settled and asked to tell the person.
    AutomationNotice {
        /// The run the node belongs to.
        run_id: WorkflowRunId,
        /// The node, as the workflow's definition names it. With the run it is what the item is
        /// keyed on: one node of one run is one item.
        node_id: String,
        /// The workflow revision or causal chain the run belongs to.
        subject: AttentionAutomationSubject,
        /// What the notice says, in the words the workflow's author wrote. The engine keeps them
        /// clipped to the bound one summary carries.
        summary: String,
        /// The grant the workflow acts under, when the journal can name one.
        ///
        /// It decides which paired devices may see the item: one whose own grant it is.
        grant_id: Option<GrantId>,
    },
    /// The authority feed this host reads answered that it was removed from it.
    ///
    /// The host learns no revocation from the feed again, and a revocation an owner published
    /// there and the host had not applied is gone. An owner who did not remove it needs to know.
    AuthorityFeedRemoved,
    /// The host reads another authority feed, or none, so the one that removed it no longer
    /// matters.
    AuthorityFeedLeft,
}

/// One typed event, with where it came from and when the host recorded it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceEvent {
    /// Where the event sat in its retained source.
    pub cursor: EventCursor,
    /// When the host recorded it.
    pub at_ms: TimestampMs,
    /// Where [`SourceEvent::at_ms`] sits on the only clock an interval can be measured on.
    ///
    /// The engine measures an interval from a moment an event names - how long a condition has
    /// stood - against the clock it reads now, and the only clock that answers that is the
    /// boot-scoped continuous one. A producer that read it when it recorded the event says so
    /// here; one that did not, or one from another boot, gives the engine nothing to measure
    /// across, and the interval starts where the engine reads the record. That makes a reminder
    /// late rather than making it fire the moment somebody corrects a wall clock.
    pub at_anchor: Option<Anchor>,
    /// What it says.
    pub kind: EventKind,
}

impl SourceEvent {
    /// Builds an event whose recorded moment has no place on this engine's clock.
    #[must_use]
    pub const fn new(cursor: EventCursor, at_ms: TimestampMs, kind: EventKind) -> Self {
        Self {
            cursor,
            at_ms,
            at_anchor: None,
            kind,
        }
    }

    /// Builds an event whose producer read the continuous clock when it recorded the moment.
    #[must_use]
    pub const fn anchored(
        cursor: EventCursor,
        at_ms: TimestampMs,
        anchor: Anchor,
        kind: EventKind,
    ) -> Self {
        Self {
            cursor,
            at_ms,
            at_anchor: Some(anchor),
            kind,
        }
    }
}
