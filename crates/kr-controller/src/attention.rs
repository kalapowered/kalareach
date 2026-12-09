//! The environment's attention store, hosted by the control daemon.
//!
//! One store holds the attention inbox, the review state and the visits of every session this
//! environment runs. It lives here because it has to outlive every session: completed work waiting
//! for review stays after the session that produced it has ended, and a paired device reads one
//! inbox rather than one per session. A session's own records stay in its journal. The store reads
//! them through a connection of its own to each live session's worker, declared for this purpose,
//! and from a closed session's journal once the session has ended.
//!
//! # Reading a session
//!
//! For every live session a link holds one request for the records past the store's cursors; the
//! worker answers it as soon as it commits a question transition, a host event, the transition of
//! a pending approval or a privacy transition, and after a bounded wait otherwise. A page that
//! reached the head of every source
//! certifies everything the session committed before the moment it was read, and a timer of that
//! session is decided only up to that moment: an answer on a page the store has not read never
//! becomes a reminder. A link that stops certifies nothing, and its session's timers wait.
//!
//! # A session that ends
//!
//! Once this daemon records a session's closure, the store reads what is left of its sources from
//! the journal and then ends the session's live conditions: a pending approval or question and its
//! reminder leave the inbox as ended, never as answered, and review work stays. A closure written
//! over a worker this host could not confirm had ended opens nothing: its sources are marked as
//! gaps with no known end and its items stay, uncertain.
//!
//! # The workflow journal's alerts
//!
//! The environment's own source is the workflow journal's attention records: a workflow revision or
//! a causal chain that one of its own limits paused, a revision that a refusal of its definition at
//! admission paused, and a revision enabled again. The store reads them as the journal's registered
//! attention consumer. Each pass registers, reads the records past the store's own cursor, commits
//! what they raise or end, and only then tells the journal how far the store has read, so a daemon
//! that stops between the two neither loses a record nor counts one twice. A journal that says the
//! store has read further than the store's cursor holds is a store that lost what it had written:
//! what the journal still keeps of that range is read again and the whole range is recorded as a
//! gap, in one write.
//!
//! # Text
//!
//! The store keeps none of a session's text. A read that serves text asks the record's owner for
//! it when it serves the page: the live worker over its link, or the closed session's journal. A
//! paired device is served the host's own words and no session text.
//!
//! # The privacy fence
//!
//! Once a session commits a privacy generation that enables privacy mode, no text it answered with
//! under an earlier generation may leave this daemon, however long a read has been holding it.
//! Every live answer carries the generation it was decided under and the end of its release
//! lease, and a response carries a ticket of them. The text is released, one transport write at a
//! time, only while its session's latest statement says no transition is in progress, its
//! generation is the one recorded for the session, and its lease has the margin left; the check
//! runs before every write under a lock that applying a statement takes exclusively, so once a
//! statement raising a transition is acknowledged no release of that session's text is under way.
//! A worker that hears nothing back waits out its leases before it commits instead.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use kr_attention::host::{ActionKey, Answer as Answered, Mutation, Performed};
use kr_attention::{
    Attention, Claimant, Content, DeviceScope, EventCursor, EventKind, HostReading, Liveness,
    Origin, SourceEvent, Text, Viewer,
};
use kr_automation::store::{ATTENTION_CONSUMER, ATTENTION_EVENTS};
use kr_automation::{AttentionOutboxRecord, AttentionSubject, JournalEvent, WorkflowStore};
use kr_ipc::client::BoundLink;
use kr_ipc::framed::CheckedWrite;
use kr_protocol::attention::ChangeSummary;
use kr_protocol::attention::{
    AttentionAcknowledgeParams, AttentionApprovalRecord, AttentionAutomationSubject,
    AttentionBarrier, AttentionBarrierAcknowledged, AttentionHostRecord, AttentionQuestionRecord,
    AttentionQuietHoursParams, AttentionQuietHoursResult, AttentionReadParams, AttentionRecordRef,
    AttentionSource, AttentionSourcePage, AttentionSourcesRequest, AttentionTextRequest,
    MAX_ATTENTION_SOURCE_RECORDS, MAX_ATTENTION_SOURCE_WAIT_MS, MAX_ATTENTION_TEXT_RECORDS,
    MAX_LOG_VIEW_FILTER_LEN, MAX_LOG_VIEW_ID_LEN, MAX_RETAINED_ATTENTION_ITEMS,
    MAX_RETAINED_LOG_VIEWS, ReviewAcknowledgeParams, ReviewAcknowledgeResult, ReviewReadParams,
    ReviewReadResult, ReviewSubject, VisitAcknowledgeParams, VisitAcknowledgeResult,
    VisitChangedParams,
};
use kr_protocol::envelope::{
    ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::gateway::PendingState;
use kr_protocol::ids::{ActorId, ApprovalRequestId, GrantId, RequestId, SessionId};
use kr_protocol::method::{Method, MethodGroup};
use kr_protocol::question::QuestionEventKind;
use kr_protocol::scalars::{Nullable, SecretBytes32, TimestampMs, U64};
use kr_worker::history_filter::{HistoryFilter, Surface, ViewerScope};

use crate::directory::KnownWorker;
use crate::error::{ControllerError, Result};
use crate::given::{Given, Recorded};
use crate::service::LeaseAsked;

mod change_sets;
pub mod order;

/// What one answer of a method in this group is.
pub type Answer<T> = std::result::Result<T, ProtocolError>;

/// The longest a link waits for a page beyond the wait it asked the worker to hold.
const PAGE_GRACE: Duration = Duration::from_secs(15);

/// How long the first push of a waiting agent is held back while a terminal that can give input is
/// attached to its session, so that a person at the terminal answers the prompt before a phone is
/// told of it.
pub const AGENT_PUSH_GRACE_MS: u64 = 20_000;

/// The longest a read waits for a live session's text.
///
/// It is headroom inside a text's release lease: a read that waited its whole bound normally still
/// holds its answers inside their release windows, though scheduling or a slow reader can use that
/// up, and the check before each write is what decides.
const TEXT_WAIT: Duration = Duration::from_secs(3);

/// How long before its lease ends a text stops being released: the time allowed between one
/// reading of the clock and the one transport write it admits.
const RELEASE_MARGIN_MS: u64 = 1_000;

/// The longest an acknowledgement of a worker's statement waits for the link's writer and its
/// write.
const ACKNOWLEDGEMENT_WAIT: Duration = Duration::from_secs(2);

/// The longest a connection to a worker takes to be made, verified and declared.
const CONNECT_WAIT: Duration = Duration::from_secs(10);

/// How soon a closed session the store could not finish is tried again.
const CLOSURE_RETRY: Duration = Duration::from_secs(5);

/// The longest a closed session whose journal is held back waits between tries. Each try that
/// finds it held back doubles the wait from [`CLOSURE_RETRY`] up to this.
const CLOSURE_RETRY_MAX: Duration = Duration::from_secs(5 * 60);

/// How long a closed session whose journal has been held back `holds` times waits for its next try.
fn held_back_wait(holds: u32) -> Duration {
    CLOSURE_RETRY
        .saturating_mul(1_u32 << holds.saturating_sub(1).min(16))
        .min(CLOSURE_RETRY_MAX)
}

/// A closed session whose journal is held back: how many tries found it so, and the moment on the
/// continuous clock before which it is not tried again.
#[derive(Clone, Copy, Debug)]
struct Held {
    holds: u32,
    /// How many of the tries found the migration of the journal failing. A try that found the
    /// journal held back for another reason does not count, and does not reset the count.
    failures: u32,
    not_before_ms: u64,
}

/// How many tries that find a closed session's journal failing to migrate the store makes before it
/// finishes the session with gaps, as it does for a journal it cannot read. With the waits that
/// grow from [`CLOSURE_RETRY`] to [`CLOSURE_RETRY_MAX`] that is about twenty minutes. The count is
/// kept in memory and starts again with the daemon. If the store cannot take the gaps that end the
/// session, the count is kept, and the next look that finds the migration failing ends it.
const FAILED_MIGRATION_TRIES: u32 = 10;

/// How often the records of expired actions are let go of.
const FORGET_EVERY_MS: u64 = 60 * 60 * 1_000;

/// The first wait before a link that failed is opened again, doubled up to [`MAX_RELINK`].
const FIRST_RELINK: Duration = Duration::from_millis(500);

/// The longest wait before a link that failed is opened again.
const MAX_RELINK: Duration = Duration::from_secs(30);

/// How often the store is looked at when no timer is due sooner.
const MAINTENANCE: Duration = Duration::from_secs(60);

/// How soon the maintenance loop reads the host's clock again while the host owes its record
/// something decided about it.
///
/// A reading writes what is owed before it answers, and without a request the next reading is the
/// loop's own: the first reading that finds a write owed wakes the loop, and while the host owes
/// anything it comes back this soon.
const CLOCK_WRITE_RETRY: Duration = Duration::from_secs(5);

/// How long the record of an action is kept, after which a repeat is a new request.
const ACTION_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1_000;

/// The records one page asks for from each source.
const PAGE_RECORDS: u64 = MAX_ATTENTION_SOURCE_RECORDS;

/// A time-zone name a quiet-hours window records, in bytes.
const MAX_ZONE_LEN: usize = 128;

/// The largest number this store writes down exactly.
const MAX_STORED_COUNTER: u64 = i64::MAX as u64;

/// How long the store waits before it reads the workflow journal's attention records again after
/// a pass that failed.
///
/// A pass that finds nothing wrong waits for the journal to change and keeps no timer. One that
/// failed is made again after this, whatever the journal does meanwhile: a pass that wrote before
/// it failed has raised the journal's change signal itself, and the cause of a failure can go
/// without any write.
const AUTOMATION_EVERY: Duration = Duration::from_secs(2);

/// The workflow journal's attention records one read takes.
const AUTOMATION_PAGE: usize = 256;

/// The first version of each change set that a device's history reaches, and the exact versions
/// the host found inside its grant, as the host read them from the store of change sets before it
/// took the attention store.
///
/// A change set that has no entry, or an entry with no version, shows no version of it to the
/// device: the table is read for the change sets a request names, and a version recorded after it
/// was read is shown from the next request. A version the device sends back is held only when the
/// host read it, for that request, and found its record inside the grant.
#[derive(Clone, Debug, Default)]
pub struct Floors {
    floors: Arc<BTreeMap<kr_protocol::ids::ChangeSetId, Option<u64>>>,
    held: Arc<BTreeSet<(kr_protocol::ids::ChangeSetId, u64)>>,
}

impl Floors {
    fn floor(&self, change_set_id: kr_protocol::ids::ChangeSetId) -> Option<u64> {
        self.floors.get(&change_set_id).copied().flatten()
    }

    fn holds(&self, change_set_id: kr_protocol::ids::ChangeSetId, version: u64) -> bool {
        self.held.contains(&(change_set_id, version))
    }
}

/// Who is asking, in a form that can travel to a task of its own.
#[derive(Clone, Debug)]
pub enum Caller {
    /// The owner at this machine, on the daemon's own socket, who sees everything.
    Owner,
    /// A paired device, which sees what its grant admits.
    Device {
        /// The grant the device holds.
        grant_id: GrantId,
        /// Whether the grant carries `session.view`.
        session_view: bool,
        /// Whether the grant carries `automation.manage`.
        automation_manage: bool,
        /// Whether the grant carries `host.manage`.
        host_manage: bool,
        /// Whether the request came through a paired owner device's own door and its connection
        /// selected the quiet item capability, which is what lets the device be shown the entry of
        /// an item. Absent means false: [`Caller::device`] makes it so, and
        /// [`Caller::reading_items`] is the one place it is turned on.
        items_readable: bool,
        /// The environments the grant's selector admits.
        environments: kr_protocol::grant::EnvironmentSelector,
        /// The sessions the grant's selector admits.
        sessions: kr_protocol::grant::SessionSelector,
        /// What the grant's history reaches, decided by the one filter every delivery path asks.
        history: HistoryFilter,
        /// The first version of each change set that the history reaches, for a request that is
        /// shown review subjects of change sets: see `AttentionModule::with_floors`.
        floors: Floors,
    },
}

impl Caller {
    /// Builds the caller a paired device's grant describes, for a grant that started at
    /// `started_at_ms`: the moment the pairing was committed, or the invitation redeemed.
    ///
    /// A grant with no history cursor reaches from its start and nothing earlier, as it does for a
    /// notice. The caller is built as one who may view sessions, so that the filter decides when
    /// the grant's history reaches and not whether the grant may see an item: that is the store's
    /// to decide from the rights and selectors beside it.
    #[must_use]
    pub fn device(grant: &kr_protocol::grant::Grant, started_at_ms: u64) -> Self {
        Self::Device {
            grant_id: grant.grant_id,
            session_view: grant.permits(kr_protocol::rights::ActionRight::SessionView),
            automation_manage: grant.permits(kr_protocol::rights::ActionRight::AutomationManage),
            host_manage: grant.permits(kr_protocol::rights::ActionRight::HostManage),
            items_readable: false,
            environments: grant.environment_selector.clone(),
            sessions: grant.session_selector.clone(),
            history: HistoryFilter::new(ViewerScope::from_history(
                &grant.history.clone().from_start(started_at_ms),
                true,
            )),
            floors: Floors::default(),
        }
    }

    /// The same caller, shown the entries of quiet items when `readable` is true.
    ///
    /// `readable` is the connection's own answer: the device's connection selected the item
    /// capability and the request was decided under the device's own pairing grant with
    /// `host.manage`. The owner at this machine has no such door, so for it this changes nothing.
    #[must_use]
    pub fn reading_items(mut self, readable: bool) -> Self {
        if let Self::Device { items_readable, .. } = &mut self {
            *items_readable = readable;
        }
        self
    }

    /// The same caller with the first versions of change sets that the host read for one request.
    #[must_use]
    fn with_floors_table(
        &self,
        table: BTreeMap<kr_protocol::ids::ChangeSetId, Option<u64>>,
        held: BTreeSet<(kr_protocol::ids::ChangeSetId, u64)>,
    ) -> Self {
        let mut caller = self.clone();
        if let Self::Device { floors, .. } = &mut caller {
            *floors = Floors {
                floors: Arc::new(table),
                held: Arc::new(held),
            };
        }
        caller
    }

    /// What a recorded version of a change set has to be inside for this caller's grant to reach
    /// it, as the change-set service judges one: the environments and the sessions the grant
    /// selects, and the moment its history reaches back to. The owner's reach is not bounded, and
    /// has none.
    fn version_scope(&self) -> Option<crate::changeset::VersionScope> {
        match self {
            Self::Owner => None,
            Self::Device {
                environments,
                sessions,
                history,
                ..
            } => Some(crate::changeset::VersionScope {
                environments: crate::changeset::ScopedEnvironments::Selected(environments.clone()),
                workspace: None,
                sessions: Some(sessions.clone()),
                captured_since: Some(TimestampMs::new(
                    history
                        .first_moment(Surface::ChangedSinceLastVisit)
                        .unwrap_or(u64::MAX),
                )),
            }),
        }
    }

    /// Whether this caller's authority reaches back to every moment, so that nothing a record or a
    /// summary was made from can lie outside what it may see: the owner's always does, and a paired
    /// device's does when its grant's history starts at the beginning of time, as the grant of an
    /// owner's own device does.
    ///
    /// A summary is generated text, written from every change in an interval and from the session
    /// text those changes name. The moments the log keeps are when the host observed each change,
    /// which does not date the text a change names, so a summary is served only to a caller for
    /// whom no moment is outside its history.
    #[must_use]
    pub fn reaches_every_moment(&self) -> bool {
        match self {
            Self::Owner => true,
            Self::Device {
                session_view,
                history,
                ..
            } => *session_view && history.first_moment(Surface::Summary) == Some(0),
        }
    }

    /// How much of a session's content this caller is served.
    ///
    /// The owner is served the text of every item and change. A paired device is served the
    /// host's own words and no item or change text, whatever its grant's history reaches: the
    /// history bound decides which items and changes it is shown, and never releases their text.
    #[must_use]
    pub const fn content(&self) -> Content {
        match self {
            Self::Owner => Content::Whole,
            Self::Device { .. } => Content::Narrowed,
        }
    }

    /// Runs `with` with the store's view of this caller.
    fn view<T>(&self, with: impl FnOnce(&Viewer<'_>) -> T) -> T {
        match self {
            Self::Owner => with(&Viewer::Owner),
            Self::Device {
                grant_id,
                session_view,
                automation_manage,
                host_manage,
                items_readable,
                environments: _,
                sessions,
                history,
                floors,
            } => {
                let admits = |session_id: SessionId| sessions.admits(session_id);
                let floor = |change_set_id| floors.floor(change_set_id);
                let holds = |change_set_id, version| floors.holds(change_set_id, version);
                with(&Viewer::Device(DeviceScope {
                    grant_id: *grant_id,
                    session_view: *session_view,
                    automation_manage: *automation_manage,
                    host_manage: *host_manage,
                    items_readable: *items_readable,
                    admits_session: &admits,
                    change_set_floor: &floor,
                    change_set_holds: &holds,
                    // A grant whose history reaches back to no moment reaches no dated item.
                    history_from_ms: history
                        .first_moment(Surface::ChangedSinceLastVisit)
                        .unwrap_or(u64::MAX),
                }))
            }
        }
    }
}

/// How the daemon reaches one session's worker for its attention link.
pub trait Reach: Send + Sync {
    /// Opens a connection to the worker, verified and declared for attention, speaking for this
    /// daemon's generation.
    fn connect<'a>(
        &'a self,
        worker: &'a KnownWorker,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>;

    /// Answers whether the closure this host recorded for a session leaves a worker it could not
    /// account for: one written over a death this host did not confirm. A closure it cannot read
    /// is answered the same way.
    fn unaccounted<'a>(
        &'a self,
        session_id: SessionId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>>;

    /// Answers whether privacy mode's cleanup of a closed session is still owed: until the archive
    /// has recorded the privacy state in its journal and removed what it retained, the text the
    /// journal holds is not served. A record that cannot be read is answered as owed.
    fn cleanup_owed<'a>(
        &'a self,
        session_id: SessionId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>>;

    /// Returns the journal of a closed session, brought to the schema this build reads, when it
    /// can be opened, and says when it is held back for now instead.
    fn closed_journal(&self, session_id: SessionId) -> ClosedJournal;

    /// Returns the oldest output position a closed session's spool still retains, when it can be
    /// read.
    fn output_floor(&self, session_id: SessionId) -> Option<u64>;
}

/// Which sessions this host holds.
pub trait HeldSessions: Send + Sync {
    /// Answers whether this host holds the session: a worker is known for it, or its closure is
    /// recorded.
    fn holds<'a>(
        &'a self,
        session_id: SessionId,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>>;
}

/// What a closed session's journal can be asked for.
pub enum ClosedJournal {
    /// The journal, at the schema this build reads.
    Open(Box<kr_worker::journal::Journal>),
    /// The journal is of an earlier schema and cannot be brought forward yet, because a worker of
    /// the session may still own it or another recovery holds it. A later look may open it.
    HeldBack,
    /// The journal is of an earlier schema, and bringing it forward was tried and failed. A later
    /// look may succeed; after ten looks that found it failing the store finishes the session with
    /// gaps. A look that finds the journal held back is not one of the ten.
    Failing,
    /// The journal is not there or cannot be read.
    Unreadable,
}

impl ClosedJournal {
    /// The journal, where it can be opened.
    #[must_use]
    pub fn open(self) -> Option<kr_worker::journal::Journal> {
        match self {
            Self::Open(journal) => Some(*journal),
            Self::HeldBack | Self::Failing | Self::Unreadable => None,
        }
    }
}

/// The worker one session is reached at.
struct Watched {
    /// The latest worker the daemon added for the session.
    worker: KnownWorker,
    /// Counts the workers named for the session, so a connection made to an earlier one is known
    /// for what it is.
    revision: u64,
    /// Told when a newer worker is named, so a connection still being made to the one before it
    /// is given up.
    replaced: Arc<tokio::sync::Notify>,
}

/// What the module knows about each session it reads.
#[derive(Default)]
struct Origins {
    /// The live link to each session's worker.
    links: BTreeMap<SessionId, Arc<Link>>,
    /// The sessions a link is being kept open for.
    watched: BTreeSet<SessionId>,
    /// The worker each of those sessions is reached at.
    workers: BTreeMap<SessionId, Watched>,
    /// Each live session's latest certificate: the moment of its latest page that reached the
    /// head of every source.
    certified: BTreeMap<SessionId, u64>,
    /// The environment's latest certificate: the moment of its latest read that reached the end of
    /// the workflow journal's attention records.
    environment_certified: Option<u64>,
    /// Each live session's oldest retained output position, from its latest page.
    output_floor: BTreeMap<SessionId, u64>,
    /// Sessions whose closure this daemon recorded and whose journals are being read to the end.
    closing: BTreeSet<SessionId>,
    /// Sessions closed over a worker this host could not confirm had ended.
    unaccounted: BTreeSet<SessionId>,
    /// Sessions whose closure this daemon has begun and not finished: from the moment their link
    /// is dropped, before anything is awaited, until the store has finished them.
    ended: BTreeSet<SessionId>,
    /// Closed sessions the store could not finish yet, which the maintenance loop tries again.
    unfinished: BTreeSet<SessionId>,
    /// The closed sessions among those whose journal is held back for now, with how long they wait.
    held_back: BTreeMap<SessionId, Held>,
    /// Closing sessions whose journal a read has opened since their last try began, so that the
    /// hold on them has lifted and the try in progress must not put a wait back.
    lifted: BTreeSet<SessionId>,
}

/// How far the store has read each origin, as a timer pass is told it: the moment up to which it
/// has read every record the origin committed.
#[derive(Clone, Debug, Default)]
struct Certificates {
    /// Each live session's.
    sessions: BTreeMap<SessionId, u64>,
    /// The environment's.
    environment: Option<u64>,
}

impl Certificates {
    fn of(origins: &Origins) -> Self {
        Self {
            sessions: origins.certified.clone(),
            environment: origins.environment_certified,
        }
    }

    fn at(&self, origin: &Origin) -> Option<u64> {
        match origin {
            Origin::Session(session_id) => self.sessions.get(session_id).copied(),
            Origin::Environment => self.environment,
        }
    }
}

/// What this daemon knows of one session's privacy fence.
#[derive(Clone, Copy, Debug, Default)]
struct SessionFence {
    /// The greatest privacy generation seen for the session, on a statement, a page or a text
    /// answer.
    recorded: Option<u64>,
    /// Whether the latest statement applied from the session's worker says a transition is in
    /// progress.
    barrier: bool,
    /// Whether the session was closed over a worker the host could not confirm had ended. Such a
    /// worker may still be running and changing its privacy state where this daemon cannot see
    /// it, so nothing it answered is released after the closure is recorded.
    unaccounted: bool,
}

/// What must still hold for a response's session text to be released.
///
/// One entry for each live answer the response holds text from. Text read from a finished
/// session's journal has no entry: it is held to the privacy state it was read under, as text a
/// model wrote is, and none is read while privacy mode is on or its cleanup of the session is
/// owed. A response that carries either also holds the privacy state that text was decided
/// under.
#[derive(Clone, Debug, Default)]
pub struct Ticket {
    entries: Vec<TicketEntry>,
    /// The privacy states the daemon's own readings of text were decided under: text a model wrote
    /// and text read from a closed session's journal.
    generated: Vec<Generated>,
}

/// Text the daemon read itself that a response carries, and the privacy state it was read under:
/// text a model wrote, or text read from a closed session's journal.
///
/// Privacy mode removes what a model wrote of a session at the moment it is enabled, and a closed
/// session's journal serves none of its text once the archive has written the state into it, so
/// the text is released only while the state is the one it was read under: not private, and in the
/// same generation. The worker's own fence says nothing of it, since the daemon holds this text
/// and the worker did not answer it.
#[derive(Clone, Debug)]
pub(crate) struct Generated {
    state: crate::privacy::PrivacyState,
    decided: crate::privacy::Published,
}

impl Generated {
    /// Text a model wrote, read while `state` said `decided`.
    pub(crate) const fn read_under(
        state: crate::privacy::PrivacyState,
        decided: crate::privacy::Published,
    ) -> Self {
        Self { state, decided }
    }
}

/// The privacy state a response's generated text is released under, held for as long as a write
/// of it is made: privacy mode cannot be published in between.
struct Standing<'a> {
    _readings: Vec<crate::privacy::Reading<'a>>,
}

#[derive(Clone, Copy, Debug)]
struct TicketEntry {
    session_id: SessionId,
    /// The generation the answer was decided under.
    generation: Option<u64>,
    /// When the answer's lease ends, on the machine's continuous clock.
    release_until: u64,
}

impl Ticket {
    /// Returns the privacy generation the text read from one session's worker was decided under:
    /// none when no text was read, and an error when a worker did not say which, or answered under
    /// more than one, so that nothing can be said of the text's generation.
    fn generation_of(
        &self,
        session_id: SessionId,
    ) -> std::result::Result<Option<kr_worker::privacy::PrivacyGeneration>, ()> {
        let mut found: Option<u64> = None;
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.session_id == session_id)
        {
            let generation = entry.generation.ok_or(())?;
            if found.is_some_and(|earlier| earlier != generation) {
                return Err(());
            }
            found = Some(generation);
        }
        Ok(found.map(kr_worker::privacy::PrivacyGeneration::new))
    }

    /// A ticket for a response whose only text is text a model wrote, read under `generated`.
    pub(crate) fn of_generated(generated: Generated) -> Self {
        Self {
            entries: Vec::new(),
            generated: vec![generated],
        }
    }

    /// Returns true when the ticket names no text that needs a check.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.generated.is_empty()
    }

    /// Takes the privacy states the daemon's own readings were decided under, and none when any
    /// has moved or is moving. It waits for nothing. A ticket with no such text stands on nothing.
    fn standing(&self) -> Option<Standing<'_>> {
        self.generated
            .iter()
            .map(|generated| {
                generated
                    .state
                    .try_reading()
                    .filter(|reading| reading.published() == generated.decided)
            })
            .collect::<Option<Vec<_>>>()
            .map(|readings| Standing {
                _readings: readings,
            })
    }

    /// Answers whether everything the ticket names may be released at `now`: the privacy state its
    /// generated text was read under stands, and its session text may be released
    /// ([`Self::holds_text`]).
    fn holds(&self, fences: &BTreeMap<SessionId, SessionFence>, now: u64) -> bool {
        self.standing().is_some() && self.holds_text(fences, now)
    }

    /// Answers whether every session text the ticket names may be released at `now`: its session's
    /// barrier is lowered, the session was not closed over a worker the host could not account
    /// for, the generation its answer was decided under is the one recorded, and its lease has more
    /// than the margin left.
    fn holds_text(&self, fences: &BTreeMap<SessionId, SessionFence>, now: u64) -> bool {
        self.entries.iter().all(|entry| {
            let fence = fences.get(&entry.session_id).copied().unwrap_or_default();
            !fence.barrier
                && !fence.unaccounted
                && entry.generation.is_some()
                && fence.recorded == entry.generation
                && now.saturating_add(RELEASE_MARGIN_MS) < entry.release_until
        })
    }
}

/// The lease and the registration that an answer is held to as it is written
/// ([`AttentionModule::write_released_held`]).
pub struct LeaseHold<'a> {
    /// What stops the answer being written now: none while the lease holds and the registration
    /// stands, and otherwise what is written instead of an answer none of which has gone, in the
    /// words of the member that refused. Where none stops it, what the question was asked with is
    /// left in `asked`, which the writer lets go only after the transport's write.
    pub refused:
        &'a (dyn Fn(&mut LeaseAsked) -> Option<kr_protocol::envelope::ControlFrame> + Sync),
}

/// One read of this group's answer, ready to be released to the reader who asked.
#[derive(Debug)]
pub struct Released {
    /// The answer, with the session text it carries.
    frame: ControlFrame,
    /// The same answer with all of that text withheld, when it carries any.
    withheld: Option<ControlFrame>,
    /// What must still hold for that text to be released.
    ticket: Ticket,
}

impl Released {
    /// The answer to the request `request_id` that a read came to, with what releasing it takes.
    pub(crate) fn of(request_id: RequestId, read: Answer<Read>) -> Self {
        match read {
            Ok(Read {
                value,
                text: Some((withheld, ticket)),
            }) => Self {
                frame: frame(request_id, Ok(value)),
                withheld: Some(frame(request_id, Ok(withheld))),
                ticket,
            },
            Ok(Read { value, text: None }) => Self {
                frame: frame(request_id, Ok(value)),
                withheld: None,
                ticket: Ticket::default(),
            },
            Err(error) => Self {
                frame: frame(request_id, Err(error)),
                withheld: None,
                ticket: Ticket::default(),
            },
        }
    }
}

/// A read's answer, with what it takes to release it.
pub(crate) struct Read {
    /// The answer, with any session text it carries.
    value: ParamsValue,
    /// When it carries live session text or text a model wrote: the same answer with that text
    /// withheld, and the ticket its release is bound by.
    text: Option<(ParamsValue, Ticket)>,
}

impl Read {
    /// An answer that carries no live session text.
    pub(crate) const fn plain(value: ParamsValue) -> Self {
        Self { value, text: None }
    }

    /// The same answer with its session text withheld, when it carries any.
    pub(crate) fn withheld(&self) -> Option<&ParamsValue> {
        self.text.as_ref().map(|(withheld, _)| withheld)
    }

    /// An answer whose live session text, if it carries any, is released under `ticket`.
    pub(crate) fn with(value: ParamsValue, withheld: ParamsValue, ticket: Ticket) -> Self {
        if ticket.is_empty() {
            return Self::plain(value);
        }
        Self {
            value,
            text: Some((withheld, ticket)),
        }
    }
}

/// A point in this module's work that a test can stop it at: the work says it has arrived and
/// waits there until the test lets it go. Armed once, it fires once.
#[cfg(any(test, feature = "testing"))]
#[derive(Debug, Default)]
pub(crate) struct Pause(
    std::sync::Mutex<
        Option<(
            std::sync::mpsc::SyncSender<()>,
            std::sync::mpsc::Receiver<()>,
        )>,
    >,
);

#[cfg(any(test, feature = "testing"))]
impl Pause {
    /// Arms the pause. Returns the end that says the work has arrived, and the end that lets it go.
    pub(crate) fn arm(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        let (arrived, watch) = std::sync::mpsc::sync_channel(1);
        let (release, go) = std::sync::mpsc::sync_channel(1);
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Waits here when the pause is armed, until it is let go or [`Pause::HOLDS_AT_MOST`] has
    /// passed. A case that ends before it lets the pause go does not hold the program with it.
    pub(crate) fn wait(&self) {
        let armed = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            crate::service::hold_this_thread(|| {
                let _ = go.recv_timeout(Self::HOLDS_AT_MOST);
            });
        }
    }

    /// The longest that an armed pause holds the work that has arrived at it.
    pub(crate) const HOLDS_AT_MOST: std::time::Duration = std::time::Duration::from_secs(60);
}

/// What the attention store asks of the host about its wall clock.
///
/// The host's one decision about the clock answers it, so the store withholds quiet hours and
/// forgets action records on the same clock every other collection of the host forgets on: a
/// rollback any of them finds is found for all, and one owner's retrust frees all.
pub(crate) trait HostClock: Send + Sync {
    /// One reading of the wall clock, and whether it proves what the store uses it for.
    /// `platform_qualified` is whether the platform's time service qualified at this reading.
    /// `None` when the host cannot answer, which the store reads as unproven.
    fn watch(&self, platform_qualified: bool) -> Option<crate::service::net::clock_trust::Watched>;

    /// Whether the host lets a record whose retention is counted from `reading_ms` be forgotten:
    /// the one check every collection passes.
    fn may_forget_at(&self, reading_ms: u64) -> bool;
}

/// The environment's attention store, as the daemon holds it.
pub struct AttentionModule {
    /// Each session's privacy fence, and the lock every release of session text is made under:
    /// held shared for one checked write, and exclusively to apply a statement or move a recorded
    /// generation. Its queue is fair, so an exclusive request stops new shared admissions and waits
    /// only for the holders admitted before it.
    release: tokio::sync::RwLock<BTreeMap<SessionId, SessionFence>>,
    store: std::sync::Mutex<Attention>,
    /// The host's one decision about its wall clock, which every reading of the store goes
    /// through, once the daemon has attached it. Until it has, the store reads the wall clock as
    /// unproven and forgets nothing.
    clock: std::sync::OnceLock<Arc<dyn HostClock>>,
    /// The platform's time service, read at each reading: whether it qualifies is evidence the
    /// host's decision takes from here.
    adapter: Arc<dyn kr_worker::action::adapter::TimeAdapter>,
    /// This host's boot, as the store tells one boot's readings from another's.
    boot: kr_attention::time::BootMark,
    /// Set by a reading that found a write owed to the host's record and cleared by one that did
    /// not, so only the first wakes the maintenance loop.
    clock_owed: AtomicBool,
    origins: std::sync::Mutex<Origins>,
    /// The waits of agents that began while a terminal that can give input was attached, as the
    /// session and the moment the worker recorded each, with the reading of the machine's
    /// continuous clock at which the hold on the first push of that wait ends
    /// ([`AGENT_PUSH_GRACE_MS`]). The hold is measured on that clock, which cannot go back, and
    /// not on the wall clock.
    graced: std::sync::Mutex<BTreeMap<(SessionId, u64), u64>>,
    /// Wakes the maintenance loop when a timer may have moved.
    wake: Arc<tokio::sync::Notify>,
    /// The clock the leases of released session text are held to: the machine's continuous clock,
    /// which this host's own tests replace with one they move by hand.
    release_clock: Arc<dyn kr_ipc::clock::SharedClock>,
    /// Held for the whole of one pass over the workflow journal, so the store is that journal's one
    /// reader whoever asks for a pass.
    automation_pass: std::sync::Mutex<()>,
    /// Set once the workflow journal is being read, so it is read by one loop.
    automation_started: std::sync::OnceLock<()>,
    /// The privacy state every announcement the store decides is stamped with, once the daemon has
    /// attached it.
    privacy: std::sync::OnceLock<crate::privacy::PrivacyState>,
    /// The session names and descriptions module, which keeps the summaries a read of what
    /// changed asks for, once the daemon has attached it.
    descriptions: std::sync::OnceLock<Arc<crate::describe::DescribeModule>>,
    /// Whether the last pass over the workflow journal stopped short, so a failure that persists is
    /// reported once rather than at every pass.
    automation_failing: AtomicBool,
    /// The task that reads the workflow journal when it changes, ended with the module.
    automation_task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// What the pass over the change-set store has settled.
    change_sets: std::sync::Mutex<change_sets::ChangeSetPass>,
    /// Set once the change-set store is being read, so it is read by one loop.
    change_sets_started: std::sync::OnceLock<()>,
    /// The change-set service, held weakly, which the first versions a device's history reaches
    /// are read from. Unset until the store is being read, and then nothing of a change set's
    /// versions is shown to a device whose history does not reach every moment.
    change_set_service: std::sync::OnceLock<std::sync::Weak<kr_changeset::ChangeSetService>>,
    /// Held for the whole of one pass over the change-set store, so passes do not overlap.
    change_sets_pass: tokio::sync::Mutex<()>,
    /// Whether a version waits for a session this daemon does not hold yet.
    change_sets_waiting: AtomicBool,
    /// Woken when the change-set service records a version.
    change_sets_wake: Arc<tokio::sync::Notify>,
    /// Whether the last pass over the change-set store stopped short, so a failure that persists is
    /// reported once rather than at every pass.
    change_sets_failing: AtomicBool,
    /// The task that reads the change-set store, ended with the module.
    change_sets_task: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// How many passes over the change-set store have finished.
    #[cfg(any(test, feature = "testing"))]
    change_sets_passes: tokio::sync::watch::Sender<u64>,
    /// How many passes over the workflow journal have finished, which a test reads to see that an
    /// idle journal costs none.
    #[cfg(test)]
    automation_passes: AtomicU64,
    /// Where this host's own tests stop an action once its admission has been asked and stood,
    /// before it takes the store. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    before_store: Pause,
    /// Where this module's own tests stop a forgetting pass once the host has answered that it may
    /// forget, before the pass takes the store.
    #[cfg(test)]
    after_the_clock_answer: Pause,
    /// How many times the maintenance loop has gone into its wait, which a test reads to know the
    /// loop is waiting.
    #[cfg(test)]
    maintenance_waits: tokio::sync::watch::Sender<u64>,
    /// Where this host's own tests stop a pass that decides announcements once it holds the
    /// privacy state's read side, before it decides. Compiled away in every shipped build.
    #[cfg(any(test, feature = "testing"))]
    after_privacy_read: Pause,
    /// Where this module's own tests stop a read of what changed in a session once it has read
    /// its page, before it reads any text or asks for a summary.
    #[cfg(test)]
    after_page: Pause,
    /// The threads each pass that decided announcements ran on, which a test reads to see that no
    /// pass ran on a thread of the runtime that drives the exchanges privacy mode waits for.
    #[cfg(test)]
    decided_on: std::sync::Mutex<Vec<std::thread::ThreadId>>,
}

impl Drop for AttentionModule {
    fn drop(&mut self) {
        let task = self
            .automation_task
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
        }
        let task = self
            .change_sets_task
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
        }
    }
}

impl std::fmt::Debug for AttentionModule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AttentionModule")
            .finish_non_exhaustive()
    }
}

/// Where a push that an agent's signal caused is to leave, the store says whether its item still
/// stands: raised and not ended, as the same occurrence the push was decided for, and routed to the
/// owner's phones. An item that was cleared, settled, attended at a terminal or ended with its
/// session, or one that began again since, calls for no push. A store that cannot be read says no.
impl kr_delivery::signal_limits::SignalStanding for AttentionModule {
    fn still_waits(&self, item: &str, first_seen_ms: u64) -> bool {
        let Ok(store) = self.store() else {
            return false;
        };
        let Ok(engine) = store.engine() else {
            return false;
        };
        engine.items().any(|held| {
            held.key.as_str() == item
                && held.routing == kr_protocol::attention::AttentionRouting::OwnerPolicy
                && engine
                    .dated(held)
                    .is_some_and(|dated| dated.get() == first_seen_ms)
        })
    }
}

/// The session a pending question or approval names, when it is not the one it was raised from.
///
/// A session's ending ends these by the session they name as well as by the origin they came
/// from, so an announcement about one waits for both to be read to their end.
fn named_by(item: &kr_attention::engine::Item) -> Option<SessionId> {
    use kr_protocol::attention::AttentionRule;
    matches!(
        item.rule,
        AttentionRule::PendingApproval
            | AttentionRule::PendingInput
            | AttentionRule::InputIdleReminder
    )
    .then_some(item.session_id)
    .flatten()
}

impl AttentionModule {
    /// Opens the environment's attention store in the daemon's state directory.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the store cannot be opened: another
    /// live process holds it, or it cannot be read back or written.
    pub fn open(
        paths: &kr_ipc::paths::EnvironmentPaths,
        boot_identity: kr_protocol::identity::BootIdentity,
    ) -> Result<Self> {
        Self::open_over(
            paths,
            &boot_identity,
            Arc::new(kr_worker::action::adapter::PlatformTimeAdapter::new()),
        )
    }

    /// Opens the store as [`Self::open`] does, reading the platform's time service from `adapter`.
    fn open_over(
        paths: &kr_ipc::paths::EnvironmentPaths,
        boot_identity: &kr_protocol::identity::BootIdentity,
        adapter: Arc<dyn kr_worker::action::adapter::TimeAdapter>,
    ) -> Result<Self> {
        let boot = boot_mark(boot_identity);
        let identity = kr_ipc::identity::current_process_start_identity().map_err(|error| {
            ControllerError::RegistryUnavailable {
                detail: format!("this daemon's process cannot be identified: {error}"),
            }
        })?;
        let claimant = Claimant::new(identity, &liveness);
        let directory = paths.state_dir();
        std::fs::create_dir_all(directory).map_err(|error| {
            ControllerError::RegistryUnavailable {
                detail: format!("the attention store's directory cannot be made: {error}"),
            }
        })?;
        let store = Attention::open(
            directory.join("attention.sqlite3"),
            unproven_reading(boot),
            &claimant,
        )
        .map_err(|error| ControllerError::RegistryUnavailable {
            detail: format!("the attention store cannot be opened: {error}"),
        })?;
        Ok(Self {
            release: tokio::sync::RwLock::new(BTreeMap::new()),
            store: std::sync::Mutex::new(store),
            clock: std::sync::OnceLock::new(),
            adapter,
            boot,
            clock_owed: AtomicBool::new(false),
            origins: std::sync::Mutex::new(Origins::default()),
            graced: std::sync::Mutex::new(BTreeMap::new()),
            wake: Arc::new(tokio::sync::Notify::new()),
            release_clock: Arc::new(kr_ipc::clock::SystemSharedClock),
            automation_pass: std::sync::Mutex::new(()),
            automation_started: std::sync::OnceLock::new(),
            privacy: std::sync::OnceLock::new(),
            descriptions: std::sync::OnceLock::new(),
            automation_failing: AtomicBool::new(false),
            automation_task: std::sync::Mutex::new(None),
            change_sets: std::sync::Mutex::new(change_sets::ChangeSetPass::default()),
            change_sets_started: std::sync::OnceLock::new(),
            change_set_service: std::sync::OnceLock::new(),
            change_sets_pass: tokio::sync::Mutex::new(()),
            change_sets_waiting: AtomicBool::new(false),
            change_sets_wake: Arc::new(tokio::sync::Notify::new()),
            change_sets_failing: AtomicBool::new(false),
            change_sets_task: std::sync::Mutex::new(None),
            #[cfg(any(test, feature = "testing"))]
            change_sets_passes: tokio::sync::watch::channel(0).0,
            #[cfg(test)]
            automation_passes: AtomicU64::new(0),
            #[cfg(feature = "testing")]
            before_store: Pause::default(),
            #[cfg(test)]
            after_the_clock_answer: Pause::default(),
            #[cfg(test)]
            maintenance_waits: tokio::sync::watch::channel(0).0,
            #[cfg(any(test, feature = "testing"))]
            after_privacy_read: Pause::default(),
            #[cfg(test)]
            after_page: Pause::default(),
            #[cfg(test)]
            decided_on: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// Holds the leases of released session text to `clock`, which the daemon names, in place of
    /// the machine's own.
    #[must_use]
    pub(crate) fn on_clock(mut self, clock: Arc<dyn kr_ipc::clock::SharedClock>) -> Self {
        self.release_clock = clock;
        self
    }

    /// The reading of the clock the leases of released session text are held to.
    fn release_ms(&self) -> u64 {
        self.release_clock.boot_elapsed_ms()
    }

    /// Returns true when this module serves the method.
    #[must_use]
    pub fn serves(method: Method) -> bool {
        method.group() == MethodGroup::ReviewAndAttention
    }

    /// Checks that a mutation of this group names what its parameters name.
    ///
    /// An acknowledgement and a quiet-hours window belong to the environment, so a target naming a
    /// session is refused; a review or a visit acknowledgement belongs to the session its
    /// parameters name, and a target naming another is refused.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the two disagree or the parameters do
    /// not parse.
    pub fn check_subject(method: Method, mutation: &MutationRequest) -> Result<()> {
        if mutation.target.application_instance_id.is_present() {
            return Err(ControllerError::InvalidArgument(format!(
                "{} acts on attention, not on an application",
                method.as_str()
            )));
        }
        let named = mutation.target.session_id.as_ref().copied();
        let carried = match method {
            Method::AttentionAcknowledge => {
                let _: AttentionAcknowledgeParams = parse(&mutation.params)?;
                None
            }
            Method::AttentionQuietHours => {
                let _: AttentionQuietHoursParams = parse(&mutation.params)?;
                None
            }
            Method::ReviewAcknowledge => {
                let params: ReviewAcknowledgeParams = parse(&mutation.params)?;
                if kr_attention::review::subject_session(&params.subject) != params.session_id {
                    return Err(ControllerError::InvalidArgument(
                        "the review subject belongs to another session than the one named"
                            .to_owned(),
                    ));
                }
                Some(params.session_id)
            }
            Method::VisitAcknowledge => {
                let params: VisitAcknowledgeParams = parse(&mutation.params)?;
                Some(params.session_id)
            }
            _ => {
                return Err(ControllerError::InvalidArgument(format!(
                    "{} is not a mutation of the review and attention group",
                    method.as_str()
                )));
            }
        };
        match (named, carried) {
            (Some(_), None) => Err(ControllerError::InvalidArgument(format!(
                "{} belongs to the environment, not to one session",
                method.as_str()
            ))),
            (Some(named), Some(carried)) if named != carried => {
                Err(ControllerError::InvalidArgument(
                    "the request's target and its parameters name different sessions".to_owned(),
                ))
            }
            _ => Ok(()),
        }
    }

    /// Hands the module the privacy state the daemon publishes, so that every announcement the
    /// store decides is stamped with the generation in force and whether privacy mode was on in
    /// it. Attached once, before the store decides anything; a second call changes nothing.
    pub fn attach_privacy(&self, state: crate::privacy::PrivacyState) {
        let _ = self.privacy.set(state);
    }

    /// Hands the module the descriptions module, which keeps the summaries a read of what changed
    /// since a visit is answered with and the host that writes them. Attached once; a second call
    /// changes nothing. Without it a read that asks for a summary is answered without one.
    pub(crate) fn attach_descriptions(&self, descriptions: Arc<crate::describe::DescribeModule>) {
        let _ = self.descriptions.set(descriptions);
    }

    /// Runs one pass that may decide announcements, under a reading that carries the privacy state
    /// in force.
    ///
    /// The state's read side is held for the whole pass, so a change of privacy mode is published
    /// wholly before the pass or wholly after it, and no decision is stamped with a state that was
    /// replaced while it was being made. It is taken before the store, never inside it, and the
    /// pass waits for the store while it holds it, so a change of privacy mode waits for as long as
    /// the store does.
    ///
    /// Taking it waits behind a change that is itself waiting for the sends admitted before it, and
    /// a send holds its admission across an exchange that needs the runtime's own threads. So this
    /// runs only on a thread that may wait, the blocking pool or one of its own, and a caller that
    /// runs on the runtime goes through [`Self::deciding_on_the_blocking_pool`]. Not held across an
    /// await.
    fn deciding<T>(&self, pass: impl FnOnce(HostReading) -> T) -> T {
        #[cfg(test)]
        self.decided_on
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(std::thread::current().id());
        let held = self
            .privacy
            .get()
            .map(crate::privacy::PrivacyState::reading);
        let mut reading = self.reading();
        if let Some(held) = &held {
            let published = held.published();
            reading = reading.under(kr_attention::PrivacyStamp {
                generation: published.generation.get(),
                private: published.private,
            });
        }
        #[cfg(any(test, feature = "testing"))]
        self.after_privacy_read.wait();
        pass(reading)
    }

    /// Runs one pass that may decide announcements on the blocking pool, under [`Self::deciding`],
    /// and waits for it without holding a thread of the runtime.
    ///
    /// Every caller that runs on the runtime decides through this, as every other taker of the
    /// privacy state's read side runs on the blocking pool. Answers `None` when the pool was shut
    /// down before the pass ran, which only a stopping runtime does.
    async fn deciding_on_the_blocking_pool<T: Send + 'static>(
        self: &Arc<Self>,
        pass: impl FnOnce(&Self, HostReading) -> T + Send + 'static,
    ) -> Option<T> {
        let module = Arc::clone(self);
        match tokio::task::spawn_blocking(move || module.deciding(|reading| pass(&module, reading)))
            .await
        {
            Ok(done) => Some(done),
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(_) => None,
        }
    }

    /// Returns what the host's clocks read now, in the form the store takes.
    ///
    /// The wall clock is read through the host's one decision about it, which notices a rollback
    /// before a reading is taken from the clock and says whether the reading is proven: the same
    /// answer every other part of the host that lets go of a record by the wall clock is given.
    /// The platform's time service is asked at each reading, and whether it qualifies is what the
    /// decision takes from it. Without the decision attached the wall clock is read as unproven.
    fn reading(&self) -> HostReading {
        self.reading_and_debt().0
    }

    /// Whether the host proves its wall clock for quiet hours now, as the next reading says.
    #[cfg(test)]
    pub(crate) fn quiet_hours_provable(&self) -> bool {
        self.reading().wall_proven
    }

    /// As [`Self::reading`], and whether the host owes its record a write that the reading found
    /// or had left. A forgetting is not made while a write is owed: what the host knows of its
    /// clock is ahead of its record.
    fn reading_and_debt(&self) -> (HostReading, bool) {
        let qualified = self.adapter.read().is_qualified();
        let Some(watched) = self.clock.get().and_then(|clock| clock.watch(qualified)) else {
            return (unproven_reading(self.boot), false);
        };
        // The host owes its record a write: the first reading that finds so wakes the maintenance
        // loop, which may be in a wait it began while nothing was owed, and it comes back soon
        // after for as long as anything is.
        if watched.owed {
            if !self.clock_owed.swap(true, Ordering::Relaxed) {
                self.wake.notify_one();
            }
        } else {
            self.clock_owed.store(false, Ordering::Relaxed);
        }
        (
            HostReading::new(
                self.boot,
                kr_ipc::clock::boot_elapsed_ms(),
                watched.wall_ms,
                watched.proven,
            ),
            watched.owed,
        )
    }

    /// Attaches the host's decision about its wall clock, once the daemon exists.
    pub(crate) fn attach_clock(&self, clock: Arc<dyn HostClock>) {
        let _ = self.clock.set(clock);
    }

    fn store(&self) -> Answer<std::sync::MutexGuard<'_, Attention>> {
        self.store.lock().map_err(|_| {
            ProtocolError::new(
                ErrorCode::StorageUnavailable,
                "the attention store's lock is poisoned",
            )
        })
    }

    fn origins(&self) -> std::sync::MutexGuard<'_, Origins> {
        self.origins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Takes what a page's signal rows say: the waits that began while a terminal was attached,
    /// which the first push waits out ([`AGENT_PUSH_GRACE_MS`]) and which are forgotten once the
    /// grace has run out. The wall clock says how much of the grace a row has used up when the page
    /// is read, once; the hold then ends at a reading of the continuous clock, which a moved wall
    /// clock does not change.
    fn note_signal_rows(&self, session_id: SessionId, page: &AttentionSourcePage) {
        let wall_ms = self.reading().wall_ms.get();
        let steady_ms = self.release_ms();
        let mut graced = self
            .graced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        graced.retain(|_, until_ms| steady_ms < *until_ms);
        for record in &page.host_events.records {
            let Some(kr_protocol::attention::SessionEventNotice::AgentSignal(signal)) =
                record.session_event.as_ref()
            else {
                continue;
            };
            let used = wall_ms.saturating_sub(record.recorded_at_ms.get());
            if signal.change == kr_protocol::signal::AgentSignalChange::Waiting
                && signal.terminal
                && used < AGENT_PUSH_GRACE_MS
            {
                graced.insert(
                    (session_id, record.recorded_at_ms.get()),
                    steady_ms.saturating_add(AGENT_PUSH_GRACE_MS - used),
                );
            }
        }
    }

    /// Whether an announcement is still inside its grace: a waiting agent whose wait began with a
    /// terminal attached, announced less than [`AGENT_PUSH_GRACE_MS`] after the worker recorded it,
    /// on the continuous clock's reading `steady_ms`.
    fn held_for_grace(&self, item: &kr_attention::engine::Item, steady_ms: u64) -> bool {
        if item.rule != kr_protocol::attention::AttentionRule::AgentWaiting {
            return false;
        }
        let Some(session_id) = item.session() else {
            return false;
        };
        self.graced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(session_id, item.last_seen_ms.get()))
            .is_some_and(|until_ms| steady_ms < *until_ms)
    }

    // ----- Reads ---------------------------------------------------------------------------

    /// Serves one read of this group and returns the frame it answers with, its session text
    /// released now when its ticket holds and withheld otherwise.
    #[cfg(any(test, feature = "testing"))]
    pub async fn read_frame(
        &self,
        reach: &dyn Reach,
        caller: &Caller,
        actor: &ActorId,
        request: &Request,
    ) -> ControlFrame {
        frame(
            request.request_id,
            self.read(reach, caller, actor, request).await,
        )
    }

    /// Serves one read of this group, its session text released now when its ticket holds and
    /// withheld otherwise.
    ///
    /// # Errors
    ///
    /// Returns the refusal the store decided.
    #[cfg(any(test, feature = "testing"))]
    pub async fn read(
        &self,
        reach: &dyn Reach,
        caller: &Caller,
        actor: &ActorId,
        request: &Request,
    ) -> Answer<ParamsValue> {
        let read = self.read_texts(reach, caller, actor, request).await?;
        Ok(self.settled(read).await)
    }

    /// Decides now what a read is answered with: its text released when its ticket holds and
    /// withheld otherwise.
    pub(crate) async fn settled(&self, read: Read) -> ParamsValue {
        let Some((withheld, ticket)) = read.text else {
            return read.value;
        };
        let fences = self.release.read().await;
        if ticket.holds(&fences, self.release_ms()) {
            read.value
        } else {
            withheld
        }
    }

    /// Serves one read of this group for a reader's connection: the answer, and what
    /// [`Self::write_released_held`] needs to release the session text it carries.
    pub async fn read_released(
        &self,
        reach: &dyn Reach,
        caller: &Caller,
        actor: &ActorId,
        request: &Request,
    ) -> Released {
        Released::of(
            request.request_id,
            self.read_texts(reach, caller, actor, request).await,
        )
    }

    /// Writes a read's answer to the reader's connection, releasing its session text only while
    /// its ticket holds, and, for an answer that is also held to a lease, only while `lease`
    /// holds.
    ///
    /// Each write attempt, the first and every continuation, is one checked write made under the
    /// release lock held shared: the ticket is checked against the clock before every transport
    /// write it makes, and the wait for room happens with the lock let go. When the ticket stops
    /// holding, an answer none of which has gone is taken back and the same answer with its text
    /// withheld is written instead; one the reader has part of is not finished, and the caller
    /// ends the connection so the reader asks again.
    ///
    /// `lease` is asked before every transport write, and before the ticket's clock is compared,
    /// because the lease's question can wait for a lock. When it stops holding, an answer none of
    /// which has gone is taken back and its refusal is written instead.
    ///
    /// # Errors
    ///
    /// Returns the connection's failure, or a refusal to finish an answer the reader has part of.
    pub async fn write_released_held(
        &self,
        writer: &mut kr_ipc::framed::FrameWriter,
        kind: kr_protocol::frame::StreamKind,
        released: Released,
        lease: Option<&LeaseHold<'_>>,
    ) -> kr_ipc::Result<()> {
        let Released {
            frame,
            withheld,
            ticket,
        } = released;
        let withheld = withheld.filter(|_| !ticket.is_empty());
        if withheld.is_none() && lease.is_none() {
            return writer.write_message(&frame).await;
        }
        // What is being written, and whether its session text is still held to the ticket: the
        // answer with its text withheld carries none, and is held to the lease alone.
        let mut bytes = kr_ipc::framed::FrameWriter::encode(kind, &frame)?;
        let mut text_held = withheld.is_some();
        let mut begun = false;
        // What the lease's question was asked with, held until the transport's write has been
        // made.
        let mut asked = LeaseAsked::default();
        loop {
            let attempt = {
                let fences = self.release.read().await;
                // Held across the write itself, so privacy mode is published before the check or
                // after the write, and the generated text of an answer is never written under a
                // state that has gone.
                let standing = ticket.standing();
                // The lease is asked first, which takes the policy lock and so can wait, and the
                // ticket's clock is compared after it: no wait stands after the comparison.
                let may_write = || {
                    lease.is_none_or(|lease| {
                        // What the earlier question was asked with goes before this one's reading
                        // of the lease, as an attempt asks before each chunk it writes.
                        drop(std::mem::take(&mut asked));
                        (lease.refused)(&mut asked).is_none()
                    }) && (!text_held
                        || (standing.is_some() && ticket.holds_text(&fences, self.release_ms())))
                };
                if begun {
                    writer.resume_frame_checked(may_write)
                } else {
                    begun = true;
                    writer.begin_frame_checked(&bytes, may_write)
                }
            }?;
            drop(std::mem::take(&mut asked));
            match attempt {
                CheckedWrite::Complete => return Ok(()),
                CheckedWrite::Blocked => writer.writable().ready().await?,
                CheckedWrite::Refused => {
                    let lapsed =
                        lease.and_then(|lease| (lease.refused)(&mut LeaseAsked::default()));
                    if !writer.withdraw_unstarted() {
                        return Err(kr_ipc::IpcError::socket(
                            "write",
                            std::io::Error::other(
                                "what this answer carries may no longer be released, and part of \
                                 the answer has gone",
                            ),
                        ));
                    }
                    if let Some(refusal) = lapsed {
                        // The refusal carries no result, so it is written whatever the lease says.
                        return writer.write_message(&refusal).await;
                    }
                    if text_held && let Some(withheld) = &withheld {
                        // The ticket stopped it: the same answer without its text, which the lease
                        // still holds.
                        bytes = kr_ipc::framed::FrameWriter::encode(kind, withheld)?;
                        text_held = false;
                    }
                    // Offered afresh: the answer with its text withheld, or the same answer once
                    // more where neither stopped it any longer.
                    begun = false;
                }
            }
        }
    }

    /// Hands the delivery consumer the store, to take the announcements the store has decided, and
    /// the offer that says which of them it may take now.
    ///
    /// The store is held for the whole call, so what the consumer takes, commits and settles is one
    /// step to every other reader and writer of the store. The consumer commits to its own journal
    /// before it settles, and settles with the store before it lets go.
    ///
    /// The offer holds back an announcement about a session that is neither one the store reads
    /// nor one whose records it has finished reading, and about one closed over a worker this host
    /// could not account for: a closing session's pending questions and approvals end when the
    /// store has read what is left of its journal, and an announcement taken before that is one
    /// about a condition that is about to end. A pending question or approval that names a session
    /// without having been raised from it is held back from the moment that session's closure
    /// begins until the store has finished it. What is held back is offered again.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the store cannot be taken, and nothing is taken.
    pub fn take_for_delivery<T>(
        &self,
        consume: impl FnOnce(&mut Attention, &dyn Fn(&kr_attention::engine::Item) -> bool) -> T,
    ) -> Answer<T> {
        let mut store = self.store()?;
        // Two sets, because the two relationships are held back for different reasons. An item is
        // held with the session it was raised from until the store reads that session or has
        // finished reading it; a request that names a session it was not raised from is held
        // only while the session's closure is under way, because the environment can name a
        // session this host never held, and nothing would ever let that one go.
        let (held_by_origin, held_by_name): (BTreeSet<SessionId>, BTreeSet<SessionId>) = {
            let engine = store.engine().map_err(refusal)?;
            let origins = self.origins();
            let by_origin = engine
                .items()
                .filter_map(|item| item.origin.session())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|session_id| {
                    let reads = origins.links.contains_key(session_id)
                        || engine.is_finalised(&Origin::Session(*session_id));
                    !reads
                        || origins.closing.contains(session_id)
                        || origins.unaccounted.contains(session_id)
                })
                .collect();
            let by_name = engine
                .items()
                .filter_map(named_by)
                .filter(|session_id| origins.ended.contains(session_id))
                .collect();
            (by_origin, by_name)
        };
        // A waiting agent's first push waits out its grace while a terminal is attached: what is
        // held back is offered again, so the push goes when the grace has run out unless local
        // input has ended its pushes by then.
        let steady_ms = self.release_ms();
        let offer = |item: &kr_attention::engine::Item| {
            item.origin
                .session()
                .is_none_or(|session_id| !held_by_origin.contains(&session_id))
                && named_by(item).is_none_or(|session_id| !held_by_name.contains(&session_id))
                && !self.held_for_grace(item, steady_ms)
        };
        Ok(consume(&mut store, &offer))
    }

    /// Resolves the text of records for a delivery send, with the ticket its release is bound by.
    ///
    /// No delivery path sends session text today: this is the interface a per-chunk writer would
    /// use, and it sends the text only through [`Self::release_delivery`]. No production sender
    /// writes in one non-waiting call, which that contract needs.
    #[cfg(any(test, feature = "testing"))]
    pub async fn delivery_texts(
        &self,
        reach: &dyn Reach,
        records: &[EventCursor],
    ) -> (Vec<Option<String>>, Ticket) {
        let indexed: Vec<(usize, EventCursor)> = records.iter().copied().enumerate().collect();
        let Texts {
            served: texts,
            ticket,
            ..
        } = self.texts(reach, &indexed, &BTreeSet::new()).await;
        let mut ordered = vec![None; records.len()];
        for (index, text) in texts {
            if let Some(slot) = ordered.get_mut(index) {
                *slot = text;
            }
        }
        (ordered, ticket)
    }

    /// Runs one transport write of a delivery send of session text, only while the text's ticket
    /// holds.
    ///
    /// `write` runs under the release lock held shared, right after the ticket is checked against
    /// the clock read then, and must make at most one transport write and never wait. The consumer
    /// waits for room outside, continues bytes its transport kept only through another call, and
    /// when this answers nothing drops the text and every byte of it not yet sent and ends a
    /// message partly sent. A transport that sends bytes it holds later on its own cannot carry
    /// session text.
    #[cfg(any(test, feature = "testing"))]
    pub async fn release_delivery<T>(
        &self,
        ticket: &Ticket,
        write: impl FnOnce() -> T,
    ) -> Option<T> {
        let fences = self.release.read().await;
        ticket.holds(&fences, self.release_ms()).then(write)
    }

    /// Serves one read of this group, with the session text it carries and what releasing it
    /// takes.
    pub(crate) async fn read_texts(
        &self,
        reach: &dyn Reach,
        caller: &Caller,
        actor: &ActorId,
        request: &Request,
    ) -> Answer<Read> {
        let Some(method) = request.method.method() else {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "the method is not in the registry",
            ));
        };
        match method {
            Method::AttentionRead => {
                let params: AttentionReadParams = typed(&request.params)?;
                let page = {
                    let store = self.store()?;
                    caller.view(|viewer| {
                        store.read(actor, viewer, &params, self.reading(), caller.content())
                    })
                }
                .map_err(refusal)?;
                let mut result = page.result;
                let withheld = encode(&result)?;
                let Texts {
                    served: texts,
                    ticket,
                    ..
                } = self.texts(reach, &page.texts, &BTreeSet::new()).await;
                for (index, text) in texts {
                    if let Some(item) = result.items.get_mut(index) {
                        item.summary = Nullable(text);
                    }
                }
                Ok(Read::with(encode(&result)?, withheld, ticket))
            }
            Method::ReviewRead => {
                let params: ReviewReadParams = typed(&request.params)?;
                let caller = &self
                    .with_floors(caller, params.session_id.0, params.subject.as_ref(), None)
                    .await?;
                let store = self.store()?;
                let (reviews, more) = match params.subject.as_ref() {
                    Some(subject) => (
                        caller
                            .view(|viewer| store.review_state(actor, viewer, subject))
                            .map_err(refusal)?
                            .filter(|_| {
                                params.session_id.0.is_none_or(|session_id| {
                                    session_id == kr_attention::review::subject_session(subject)
                                })
                            })
                            .into_iter()
                            .collect(),
                        false,
                    ),
                    None => caller
                        .view(|viewer| {
                            store.review_states(
                                actor,
                                viewer,
                                params.session_id.0,
                                params.after.as_ref(),
                                params.max_reviews.get(),
                            )
                        })
                        .map_err(refusal)?,
                };
                encode(&ReviewReadResult {
                    actor_id: actor.clone(),
                    reviews,
                    more,
                })
                .map(Read::plain)
            }
            Method::VisitChanged => {
                let params: VisitChangedParams = typed(&request.params)?;
                if !caller.view(|viewer| viewer.sees_session(params.session_id)) {
                    return Err(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "this caller may not see that session",
                    ));
                }
                let floor = self.output_floor(reach, params.session_id);
                // The page and what a summary is written from are read under one hold of the
                // store, so the summary starts at the cursor the page does and ends at the head the
                // page was read at, whatever is recorded while the text is read.
                let (page, source) = {
                    let store = self.store()?;
                    let page = caller
                        .view(|viewer| {
                            store.changed(
                                actor,
                                viewer,
                                params.session_id,
                                params.max_changes.get(),
                                floor,
                                caller.content(),
                            )
                        })
                        .map_err(refusal)?;
                    let source = if params.summarise {
                        Some(
                            store
                                .summary_source(actor, params.session_id)
                                .map_err(refusal)?,
                        )
                    } else {
                        None
                    };
                    (page, source)
                };
                #[cfg(test)]
                self.after_page.wait();
                let mut result = page.result;
                let withheld = encode(&result)?;
                let Texts {
                    served: texts,
                    mut ticket,
                    silent,
                    ..
                } = self.texts(reach, &page.texts, &BTreeSet::new()).await;
                for (index, text) in texts {
                    if let Some(change) = result.changes.get_mut(index) {
                        change.summary = Nullable(text);
                    }
                }
                // Beside the changes and never among them. The answer that withholds session
                // text carries no summary: one is generated text, written from it. It is released
                // only while the privacy state it was read under holds.
                if let Some(source) = &source
                    && let Some((summary, generated)) = self
                        .summary(reach, caller, params.session_id, source, &silent)
                        .await
                {
                    result.summary = Nullable::some(summary);
                    ticket.generated.push(generated);
                }
                Ok(Read::with(encode(&result)?, withheld, ticket))
            }
            _ => Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!("{} is not a read this group serves", method.as_str()),
            )),
        }
    }

    /// Answers a read that asked for a summary of what changed since the actor's last visit: the
    /// newest one written for the interval `source` froze, from the cursor the actor had
    /// acknowledged when the page the answer carries it beside was read, and, when a newer one is
    /// wanted, the request for it.
    ///
    /// The answer does not wait for a model. It is the summary the description host has already
    /// written, held under the profile it selected and the privacy generation in force, to a
    /// caller whose history reaches every moment, and nothing when there is none, when no model
    /// runs here, when privacy mode is on and for a paired device whose grant has a bound. A
    /// request for one that is wanted is made only for a caller that is served it, so a caller
    /// that is served none starts nothing.
    async fn summary(
        &self,
        reach: &dyn Reach,
        caller: &Caller,
        session_id: SessionId,
        source: &kr_attention::visit::SummarySource,
        silent: &BTreeSet<SessionId>,
    ) -> Option<(ChangeSummary, Generated)> {
        let (Some(descriptions), Some(privacy)) = (
            self.descriptions.get().map(Arc::clone),
            self.privacy.get().cloned(),
        ) else {
            return None;
        };
        // Nothing here can say that a summary stays inside what a grant's history reaches unless
        // the grant reaches every moment ([`Caller::reaches_every_moment`]): a device whose grant
        // has a bound is served none until the source of a summary carries the moments its text
        // was produced.
        if !caller.reaches_every_moment() {
            return None;
        }
        moments(&source.changes)?;
        let (first_cursor, head) = (source.from_cursor, source.head);
        let reading = {
            let descriptions = Arc::clone(&descriptions);
            let privacy = privacy.clone();
            // Decided under the privacy state's read side, which waits behind a change of privacy
            // mode, so on a thread that may wait.
            match tokio::task::spawn_blocking(move || {
                descriptions.summary_reading(session_id, first_cursor, head, &privacy)
            })
            .await
            {
                Ok(Ok(reading)) => reading,
                _ => return None,
            }
        };
        if reading.wanted {
            self.ask_for_summary(reach, &descriptions, session_id, source, silent)
                .await;
        }
        reading.served.map(|record| {
            (
                ChangeSummary {
                    text: record.text.as_str().to_owned(),
                    from_cursor: U64::new(record.cursor.from),
                    to_cursor: U64::new(record.cursor.to),
                    from_ms: TimestampMs::new(record.from_ms),
                    to_ms: TimestampMs::new(record.to_ms),
                    model: format!("{}@{}", record.profile_id, record.profile_revision.get()),
                },
                Generated::read_under(privacy, reading.decided),
            )
        })
    }

    /// Asks the description host for a summary of the changes in a frozen interval.
    ///
    /// The text of the newest changes is read from its owner as a read of them is, and what is
    /// carried to the host is the generation that text was decided under: a host that finds
    /// privacy mode has moved since refuses the request. Nothing here is released to anybody.
    ///
    /// Nothing is asked while the text of a change is absent for now (see [`Self::texts`]): text
    /// that no owner will ever serve leaves the change without it, but text that a later look can
    /// read is waited for. `silent` names the sessions whose live worker gave no usable answer to
    /// the read this belongs to (no answer, a link that ended, or a refusal the next request may
    /// cure), which are not asked again.
    async fn ask_for_summary(
        &self,
        reach: &dyn Reach,
        descriptions: &crate::describe::DescribeModule,
        session_id: SessionId,
        source: &kr_attention::visit::SummarySource,
        silent: &BTreeSet<SessionId>,
    ) {
        let newest = newest_changes(source);
        let records: Vec<(usize, EventCursor)> = newest
            .iter()
            .enumerate()
            .filter_map(|(index, change)| change.text.record().map(|record| (index, record)))
            .collect();
        let Texts {
            served: texts,
            ticket,
            held_back,
            ..
        } = self.texts(reach, &records, silent).await;
        // A summary written without text that is only absent for now would reach the head and be
        // served as that interval's summary from then on. The next read asks again.
        if held_back {
            return;
        }
        let Ok(generation) = ticket.generation_of(session_id) else {
            return;
        };
        let read: BTreeMap<usize, String> = texts
            .into_iter()
            .filter_map(|(index, text)| text.map(|text| (index, text)))
            .collect();
        if let Some(ask) = summary_ask(session_id, source, &read, generation) {
            descriptions.ask_summary(ask);
        }
    }

    /// Returns the oldest output position a session still retains, which a visit's log views are
    /// measured against.
    ///
    /// A live session's comes with each page. A finished session's spool is read, since retention
    /// goes on after the session has ended; floors only move forward, so the later of the two is
    /// the one that holds. A session with neither retains everything as far as this host knows.
    fn output_floor(&self, reach: &dyn Reach, session_id: SessionId) -> u64 {
        let (paged, linked) = {
            let origins = self.origins();
            (
                origins.output_floor.get(&session_id).copied(),
                origins.links.contains_key(&session_id),
            )
        };
        let finished = !linked
            && self
                .store()
                .ok()
                .and_then(|store| {
                    store
                        .engine()
                        .ok()
                        .map(|engine| engine.is_finalised(&Origin::Session(session_id)))
                })
                .unwrap_or(false);
        let archived = if finished {
            reach.output_floor(session_id)
        } else {
            None
        };
        paged.max(archived).unwrap_or_default()
    }

    /// Reads the text of each record a page names, from the record's owner, as it serves now.
    ///
    /// A live session's worker answers over its link and a closed session's journal is read; a
    /// session that is neither, or whose owner does not answer in time, serves none. So does a
    /// closed session while privacy mode is on or its cleanup of the session is owed. Each request
    /// names at most as many records as a text request carries. A worker `silent` in the read this
    /// belongs to is not asked again.
    ///
    /// A closed session whose journal fails to migrate is absent for now only while the store still
    /// tries it ([`Self::finish`]); once the session is finished with gaps it reads as a journal that
    /// cannot be read.
    ///
    /// The result says whether any text is absent for now rather than for good, which is when a
    /// summary written without it would stand for the interval from then on. Text is absent for now
    /// when a closed session's journal cannot be brought forward yet; when privacy mode is on or its
    /// cleanup of a closed session is owed; when a live worker gives no answer in time, its link
    /// ends first, or it refuses in a way the next request may cure (its own journal could not be
    /// read); when a link no longer speaks for its session; and when a session the store follows (a
    /// worker it keeps a link for, or a closure it has begun) has no owner at this moment. It is
    /// not absent for now when the session was closed over a worker this host could not account for,
    /// when a journal cannot be read, when a worker refuses in a way that repeats, and when the store
    /// follows no worker or closure of the session.
    ///
    /// What was read is looked at again once every owner has answered, under the same lock a
    /// closure is recorded under: a session found closed over a worker this host could not account
    /// for serves nothing it answered, and neither does a link that no longer speaks for its
    /// session unless the session has since ended with its journal read.
    ///
    /// Each live answer that carries text adds its generation and lease end to the ticket its
    /// release is bound by, and keeps it after its session closes; text read from a finished
    /// session's journal carries a stamp of the privacy state it was read under instead.
    async fn texts(
        &self,
        reach: &dyn Reach,
        records: &[(usize, EventCursor)],
        silent: &BTreeSet<SessionId>,
    ) -> Texts {
        let mut by_session: BTreeMap<SessionId, Vec<(usize, EventCursor)>> = BTreeMap::new();
        for (index, record) in records {
            // What an approval asks is the application's to show: a broker transition has no text
            // to read, so no worker is asked for it.
            if record.source == AttentionSource::Approvals {
                continue;
            }
            if let Some(session_id) = record.origin.session() {
                by_session
                    .entry(session_id)
                    .or_default()
                    .push((*index, *record));
            }
        }
        let batch = usize::try_from(MAX_ATTENTION_TEXT_RECORDS).unwrap_or(usize::MAX);
        // The privacy state a closed session's journal is read under, taken before any of them is
        // read and without waiting, since this runs on the runtime: a change of privacy mode that
        // is being made, or is private already, leaves none of them read. A journal carries the
        // state only once the archive has written it there.
        let journals = self.privacy.get().map(|state| {
            let decided = state.try_reading().map(|reading| reading.published());
            (state.clone(), decided)
        });
        let journals_open = journals
            .as_ref()
            .is_none_or(|(_, decided)| decided.is_some_and(|decided| !decided.private));
        // Every live session is asked at once, so a read waits for the slowest worker rather than
        // for each in turn.
        let mut read = Vec::new();
        let mut journals_held_back = BTreeSet::new();
        for (session_id, wanted) in by_session {
            let mut owner = self.text_owner(session_id);
            // A closed session's text is served only while privacy mode is off and the cleanup it
            // owed, which writes that state into its journal, is done. It is held back for now and
            // not absent: a summary is not written from it until it can be read.
            if matches!(owner, TextOwner::Journal)
                && (!journals_open || reach.cleanup_owed(session_id).await)
            {
                owner = TextOwner::Nobody;
                journals_held_back.insert(session_id);
            }
            let journal = if matches!(owner, TextOwner::Journal) {
                let closed = reach.closed_journal(session_id);
                match &closed {
                    ClosedJournal::HeldBack => {
                        journals_held_back.insert(session_id);
                    }
                    // Only while the store is still trying it: a session finished with gaps
                    // because its migration kept failing no longer holds a summary back.
                    ClosedJournal::Failing => {
                        if self.origins().closing.contains(&session_id) {
                            journals_held_back.insert(session_id);
                        }
                    }
                    ClosedJournal::Open(_) => self.lift_the_wait(session_id),
                    ClosedJournal::Unreadable => {}
                }
                closed.open()
            } else {
                None
            };
            let recorded = match &owner {
                TextOwner::Link(_) => self.recorded_generation(session_id).await,
                TextOwner::Journal | TextOwner::Nobody => None,
            };
            for wanted in wanted.chunks(batch) {
                let request = AttentionTextRequest {
                    request_id: next_request(),
                    records: wanted
                        .iter()
                        .map(|(_, record)| AttentionRecordRef {
                            source: record.source,
                            sequence: U64::new(record.sequence),
                        })
                        .collect(),
                    recorded_generation: Nullable(recorded.map(U64::new)),
                };
                let answer = match &owner {
                    // A worker already found silent in this read is not made to be waited for
                    // again.
                    TextOwner::Link(_) if silent.contains(&session_id) => {
                        TextAnswer::Live(Live::Unanswered)
                    }
                    TextOwner::Link(link) => {
                        let link = Arc::clone(link);
                        TextAnswer::Asked(tokio::spawn(async move {
                            let request_id = request.request_id;
                            match link
                                .ask(ControlFrame::AttentionText(request), request_id, TEXT_WAIT)
                                .await
                            {
                                Some(ControlFrame::AttentionTextAnswer(answer)) => {
                                    Live::Text(Leased {
                                        generation: answer.privacy_generation.0.map(U64::get),
                                        release_until: answer.release_until_boot_ms.get(),
                                        texts: answer
                                            .texts
                                            .into_iter()
                                            .map(|text| text.text.0)
                                            .collect(),
                                    })
                                }
                                // The worker could not read its journal: the next request may.
                                Some(ControlFrame::Response(Response {
                                    outcome: Outcome::Error(error),
                                    ..
                                })) if error.code == ErrorCode::StorageUnavailable => {
                                    Live::Unanswered
                                }
                                // Any other refusal repeats, and the text will not come.
                                Some(_) => Live::Refused,
                                None => Live::Unanswered,
                            }
                        }))
                    }
                    TextOwner::Journal => TextAnswer::Read(journal.as_ref().and_then(|journal| {
                        kr_worker::attention_source::texts(journal, &request)
                            .ok()
                            .map(|answer| {
                                answer.texts.into_iter().map(|text| text.text.0).collect()
                            })
                    })),
                    TextOwner::Nobody => TextAnswer::Read(None),
                };
                read.push((session_id, owner.clone(), wanted.to_vec(), answer));
            }
        }
        let mut answered = Vec::with_capacity(read.len());
        for (session_id, owner, wanted, answer) in read {
            let Settled {
                texts,
                lease,
                unanswered,
            } = match answer {
                TextAnswer::Asked(asking) => asking.await.unwrap_or(Live::Unanswered).settle(),
                TextAnswer::Live(live) => live.settle(),
                TextAnswer::Read(texts) => Settled {
                    texts,
                    lease: None,
                    unanswered: false,
                },
            };
            answered.push((session_id, owner, wanted, texts, lease, unanswered));
        }
        let finalised: BTreeSet<SessionId> = self
            .store()
            .ok()
            .and_then(|store| {
                store.engine().ok().map(|engine| {
                    answered
                        .iter()
                        .map(|(session_id, ..)| *session_id)
                        .filter(|session_id| engine.is_finalised(&Origin::Session(*session_id)))
                        .collect()
                })
            })
            .unwrap_or_default();
        let origins = self.origins();
        let mut served = Vec::new();
        let mut ticket = Ticket::default();
        let mut held_back = false;
        let mut silent = BTreeSet::new();
        for (session_id, owner, wanted, texts, lease, unanswered) in answered {
            let unaccounted = origins.unaccounted.contains(&session_id);
            let still = !unaccounted
                && match &owner {
                    TextOwner::Link(link) => {
                        origins
                            .links
                            .get(&session_id)
                            .is_some_and(|current| Arc::ptr_eq(current, link))
                            || origins.closing.contains(&session_id)
                            || finalised.contains(&session_id)
                    }
                    TextOwner::Journal => true,
                    TextOwner::Nobody => false,
                };
            let texts = texts.filter(|_| still);
            // Text read from a journal is held to the state it was read under, as a model's is.
            if matches!(owner, TextOwner::Journal)
                && texts
                    .as_ref()
                    .is_some_and(|texts| texts.iter().any(Option::is_some))
                && let Some((state, Some(decided))) = &journals
            {
                ticket
                    .generated
                    .push(Generated::read_under(state.clone(), *decided));
            }
            if unanswered {
                silent.insert(session_id);
            }
            // The text is absent for now where a later look may serve it: the journal is held
            // back or privacy mode holds its text, the worker did not answer, the link no longer
            // speaks for the session, or the store follows a worker or a closure of the session
            // and none owns it at this moment.
            // A session closed over an unaccounted worker is never served, and one the store
            // follows nothing of has no owner to wait for.
            let replaced = matches!(owner, TextOwner::Link(_)) && !still;
            let between_owners = matches!(owner, TextOwner::Nobody)
                && (origins.ended.contains(&session_id)
                    || origins.watched.contains(&session_id)
                    || origins.workers.contains_key(&session_id));
            held_back |= !unaccounted
                && (journals_held_back.contains(&session_id)
                    || unanswered
                    || replaced
                    || between_owners);
            if let (Some(texts), Some((generation, release_until))) = (&texts, lease)
                && texts.iter().any(Option::is_some)
            {
                ticket.entries.push(TicketEntry {
                    session_id,
                    generation,
                    release_until,
                });
            }
            served.extend(serve(&wanted, texts));
        }
        Texts {
            served,
            ticket,
            held_back,
            silent,
        }
    }

    /// Returns the privacy generation this daemon has recorded for a session.
    async fn recorded_generation(&self, session_id: SessionId) -> Option<u64> {
        self.release
            .read()
            .await
            .get(&session_id)
            .and_then(|fence| fence.recorded)
    }

    /// Records a privacy generation seen for a session on a page or a text answer, keeping the
    /// greatest.
    async fn record(&self, session_id: SessionId, generation: Option<u64>) {
        let Some(generation) = generation else {
            return;
        };
        if self
            .release
            .read()
            .await
            .get(&session_id)
            .is_some_and(|fence| fence.recorded >= Some(generation))
        {
            return;
        }
        let mut fences = self.release.write().await;
        let fence = fences.entry(session_id).or_default();
        fence.recorded = fence.recorded.max(Some(generation));
    }

    /// Applies a worker's statement of its privacy fence, when it came from the link that speaks
    /// for its session now and after the last statement applied from that link.
    ///
    /// The release lock is held exclusively, so no release of any session's text is in progress
    /// while the fence changes, and once this returns true no release of this session's text
    /// begins until a later statement lowers its barrier. Answers whether it was applied, which is
    /// when the statement is acknowledged.
    async fn apply_statement(&self, link: &Arc<Link>, statement: &AttentionBarrier) -> bool {
        let mut fences = self.release.write().await;
        let current = self
            .origins()
            .links
            .get(&link.session_id)
            .is_some_and(|linked| Arc::ptr_eq(linked, link));
        if !current {
            return false;
        }
        {
            let mut last = link
                .last_statement
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if last.is_some_and(|last| statement.sequence.get() <= last) {
                return false;
            }
            *last = Some(statement.sequence.get());
        }
        let fence = fences.entry(link.session_id).or_default();
        fence.recorded = fence.recorded.max(statement.generation.0.map(U64::get));
        // A statement that cannot name the session's generation cannot lower a barrier: lowering
        // one at a generation nobody named would release text decided under the one before.
        fence.barrier = statement.raised || statement.generation.0.is_none();
        true
    }

    /// Returns where one session's text is read from now.
    ///
    /// A live session's worker answers over its link, and a finished or closing session's journal
    /// is read; a session closed over a worker this host could not account for serves none, and
    /// so does one that is neither live nor closed.
    fn text_owner(&self, session_id: SessionId) -> TextOwner {
        {
            let origins = self.origins();
            if origins.unaccounted.contains(&session_id) {
                return TextOwner::Nobody;
            }
            if let Some(link) = origins.links.get(&session_id) {
                return TextOwner::Link(Arc::clone(link));
            }
            if origins.closing.contains(&session_id) {
                return TextOwner::Journal;
            }
        }
        if self.finalised(session_id) {
            TextOwner::Journal
        } else {
            TextOwner::Nobody
        }
    }

    /// Answers whether the store has finished a session.
    fn finalised(&self, session_id: SessionId) -> bool {
        self.store()
            .ok()
            .and_then(|store| {
                store
                    .engine()
                    .ok()
                    .map(|engine| engine.is_finalised(&Origin::Session(session_id)))
            })
            .unwrap_or(false)
    }

    /// Applies events this daemon observed of its own, as they happen.
    ///
    /// The environment's own producers feed the store through this, and so does a host that
    /// learns of a condition in a session by a route other than the session's own records.
    ///
    /// It decides under the privacy state's read side, which waits behind a change of privacy mode
    /// that is itself waiting for a send on the wire, so it is called from a thread that may wait,
    /// never from one of the runtime's own.
    ///
    /// # Errors
    ///
    /// Returns the store's refusal; nothing about the events is kept then.
    pub fn observe(&self, events: &[SourceEvent]) -> Answer<()> {
        self.deciding(|reading| -> Answer<()> {
            let mut store = self.store()?;
            for event in events {
                store.apply(event, reading).map_err(refusal)?;
            }
            Ok(())
        })?;
        self.wake.notify_one();
        Ok(())
    }

    // ----- Mutations -----------------------------------------------------------------------

    /// Answers an action this store has already performed for this caller, if it has.
    ///
    /// It runs before the freshness window is considered, like every other retained action.
    pub async fn retained(
        &self,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Option<Recorded<ControlFrame>> {
        self.retained_frame(caller, actor, mutation, method)
            .await
            .map(Recorded::read)
    }

    /// The frame the record gives, before it is marked as read from a record.
    async fn retained_frame(
        &self,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Option<ControlFrame> {
        let key = action_key(actor, mutation, method).ok()?;
        // A store that cannot be asked is not one that holds nothing: an earlier copy of this action
        // may have been performed in it. Nor is one whose record cannot be read, or that is no
        // longer this daemon's.
        let unreadable = || {
            Some(frame(
                mutation.request_id,
                Err(ControllerError::record_unreadable("attention actions").to_protocol_error()),
            ))
        };
        let held = match self.store() {
            Ok(store) => store.answered(actor, &key.action_id),
            Err(_) => return unreadable(),
        };
        let record = match held {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(_) => return unreadable(),
        };
        if record.method != key.method || record.digest != key.digest {
            return Some(frame(
                mutation.request_id,
                Err(ProtocolError::new(
                    ErrorCode::IdConflict,
                    format!(
                        "action {} was already used for a different request",
                        key.action_id
                    ),
                )),
            ));
        }
        // A repeat of a review acknowledgement is answered in the numbers of the caller that
        // repeats it, which need the first versions its history reaches.
        let floored;
        let caller = if method == Method::ReviewAcknowledge {
            let table = match typed::<ReviewAcknowledgeParams>(&mutation.params) {
                Ok(params) => {
                    self.with_floors(caller, None, Some(&params.subject), None)
                        .await
                }
                Err(refused) => Err(refused),
            };
            match table {
                Ok(caller) => {
                    floored = caller;
                    &floored
                }
                Err(error) => return Some(frame(mutation.request_id, Err(error))),
            }
        } else {
            caller
        };
        let answer = decode_answer(&record.answer)
            .and_then(|answer| self.shown_answer(caller, actor, mutation, method, answer));
        Some(frame(mutation.request_id, answer))
    }

    /// Checks, before an action is admitted, what the store can decide about it now.
    ///
    /// Section 9 makes a refusal the host can decide a rejection rather than an outcome nobody
    /// can establish, so a value the store could not write down as given, a window that is not
    /// minutes of a day, a view past its bounds and one more actor than the store admits are
    /// answered here.
    ///
    /// # Errors
    ///
    /// Returns the refusal.
    pub fn check_mutation(
        &self,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Answer<()> {
        let store = self.store()?;
        store.check_actor(actor).map_err(refusal)?;
        match method {
            Method::AttentionAcknowledge => {
                let params: AttentionAcknowledgeParams = typed(&mutation.params)?;
                for item in &params.items {
                    storable(item.revision.get(), "an item revision")?;
                }
                caller
                    .view(|viewer| store.check_revisions(viewer, &params.items))
                    .map_err(refusal)
            }
            Method::AttentionQuietHours => {
                let params: AttentionQuietHoursParams = typed(&mutation.params)?;
                check_quiet_hours(&params)
            }
            Method::ReviewAcknowledge => {
                let params: ReviewAcknowledgeParams = typed(&mutation.params)?;
                storable(params.version.get(), "a review version")?;
                if kr_attention::review::subject_session(&params.subject) != params.session_id {
                    return Err(ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        "the review subject belongs to another session than the one named",
                    ));
                }
                if !caller.view(|viewer| {
                    viewer.sees_session(kr_attention::review::subject_session(&params.subject))
                }) {
                    return Err(unknown_subject(&params.subject));
                }
                // Read as the caller reads, so the version of a subject outside its reach is not
                // told to it by a refusal that names the version it is at.
                let state = caller
                    .view(|viewer| store.review_state(actor, viewer, &params.subject))
                    .map_err(refusal)?
                    .ok_or_else(|| unknown_subject(&params.subject))?;
                // The state is read as the caller reads it, so both numbers are the caller's. A
                // device's numbers for a change set's versions are ordered, as the versions are. A
                // completed turn's carry no order, and what one stands for is the store's to
                // decide, which it does by equality.
                let ordered = matches!(params.subject, ReviewSubject::ChangeSet { .. })
                    || !caller.view(|viewer| viewer.numbering_bound().is_some());
                if ordered && params.version.get() > state.current_version.get() {
                    return Err(ProtocolError::new(
                        ErrorCode::DraftConflict,
                        format!(
                            "{} is at version {}, not {}",
                            kr_attention::review::subject_key(&params.subject),
                            state.current_version.get(),
                            params.version.get()
                        ),
                    ));
                }
                Ok(())
            }
            Method::VisitAcknowledge => {
                let params: VisitAcknowledgeParams = typed(&mutation.params)?;
                if !caller.view(|viewer| viewer.sees_session(params.session_id)) {
                    return Err(ProtocolError::new(
                        ErrorCode::PermissionDenied,
                        "this caller may not see that session",
                    ));
                }
                check_visit(&params)?;
                cursor_of(
                    &store,
                    caller,
                    actor,
                    params.session_id,
                    params.acknowledged_cursor.get(),
                )
                .map(|_| ())
            }
            _ => Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!("{} is not a mutation this group serves", method.as_str()),
            )),
        }
    }

    /// Performs one mutation of this group as the daemon's own action, in the write that records
    /// it, under the admission it carries.
    ///
    /// The admission is asked twice: by the daemon's guarded write before the store is reached,
    /// without its deadline, and again inside the store's transaction before its first write, with
    /// it, so a deadline that passes while the write waits for the store refuses the action rather
    /// than letting it write. A receipt outlives the window that admitted its action, so the store
    /// reads the action's record before the deadline is asked, and a copy whose window passed is
    /// given the record; a mutation that carries no freshness is refused where it would write.
    ///
    /// An answer the store reads from the record of an earlier submission of the action is given
    /// as a copy.
    ///
    /// # Errors
    ///
    /// Returns the refusal the store or the admission decided.
    pub async fn write(
        &self,
        controller: &crate::service::Controller,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: &crate::authority::AdmittedMutation,
    ) -> Given<Answer<ParamsValue>> {
        let mut copied = false;
        let answer = self
            .perform(
                controller,
                caller,
                actor,
                mutation,
                method,
                carried,
                &mut copied,
            )
            .await;
        // The store returns a record before it asks the admission, and the guarded write that
        // admitted this action ended before it was read. What an earlier submission recorded goes
        // back only under the authority this attempt arrived under, asked with the answer, as the
        // caller is shown it, in hand: a fence owed or a registration replaced since the entry
        // check stops it, and the refusal is a copy that was withheld. A record that cannot be
        // read is held to it as much as one that can, since that it exists is what the caller
        // would be told.
        let reused = answer
            .as_ref()
            .is_err_and(|refusal| refusal.code == ErrorCode::IdConflict);
        if (copied || reused)
            && let Err(refusal) = controller.check_retained_in_hand(carried).await
        {
            let refusal = Err(refusal.to_protocol_error());
            return if copied {
                Given::withheld(refusal)
            } else {
                Given::fresh(refusal)
            };
        }
        Given::of(answer, copied)
    }

    /// [`Self::write`], setting `copied` when the answer is the record's.
    #[allow(clippy::too_many_arguments)]
    async fn perform(
        &self,
        controller: &crate::service::Controller,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: &crate::authority::AdmittedMutation,
        copied: &mut bool,
    ) -> Answer<ParamsValue> {
        let floored;
        let caller = if method == Method::ReviewAcknowledge {
            let params: ReviewAcknowledgeParams = typed(&mutation.params)?;
            floored = self
                .with_floors(
                    caller,
                    None,
                    Some(&params.subject),
                    Some(params.version.get()),
                )
                .await?;
            &floored
        } else {
            caller
        };
        self.check_mutation(caller, actor, mutation, method)?;
        let key = action_key(actor, mutation, method)?;
        let reading = self.reading();
        // Set when the store met a record of this action that it cannot read, which says that one
        // exists, so what it refuses with goes back as a copy does. Another request's use of the
        // identifier is no copy, and `write` holds it to the check by its code.
        let found = std::sync::atomic::AtomicBool::new(false);
        let performed = controller
            .enter_with_a_record(carried, |registry| {
                let registry: &crate::registry::Registry = registry;
                #[cfg(feature = "testing")]
                self.before_store.wait();
                let mut store = self
                    .store()
                    .map_err(|refused| ControllerError::refused(&refused))?;
                // The admission's own refusal, when that is what stopped the store, is what the
                // caller is answered with.
                let lapsed: std::cell::RefCell<Option<ControllerError>> =
                    std::cell::RefCell::new(None);
                let admit = || {
                    controller
                        .check_first_admission(registry, carried)
                        .map_err(|error| {
                            let detail = error.to_string();
                            *lapsed.borrow_mut() = Some(error);
                            kr_attention::Error::StoreUnavailable {
                                kind: kr_attention::error::StoreFault::Other,
                                detail,
                            }
                        })
                };
                let encode = |answer: &Answered| encode_answer(answer, reading);
                let performed = caller.view(|viewer| {
                    let change = match method {
                        Method::AttentionAcknowledge => {
                            let params: AttentionAcknowledgeParams = typed(&mutation.params)
                                .map_err(|refused| {
                                    Unperformed::Refused(refusal_to_error(refused))
                                })?;
                            return store
                                .perform(
                                    &key,
                                    Mutation::Acknowledge {
                                        viewer,
                                        items: &params.items,
                                    },
                                    reading,
                                    admit,
                                    encode,
                                )
                                .map_err(Unperformed::Store);
                        }
                        Method::AttentionQuietHours => {
                            let params: AttentionQuietHoursParams = typed(&mutation.params)
                                .map_err(|refused| {
                                    Unperformed::Refused(refusal_to_error(refused))
                                })?;
                            Mutation::QuietHours(params.quiet_hours.0)
                        }
                        Method::ReviewAcknowledge => {
                            let params: ReviewAcknowledgeParams =
                                typed(&mutation.params).map_err(|refused| {
                                    Unperformed::Refused(refusal_to_error(refused))
                                })?;
                            return store
                                .perform(
                                    &key,
                                    Mutation::Review {
                                        viewer,
                                        subject: &params.subject,
                                        version: params.version.get(),
                                    },
                                    reading,
                                    admit,
                                    encode,
                                )
                                .map_err(Unperformed::Store);
                        }
                        Method::VisitAcknowledge => {
                            let params: VisitAcknowledgeParams =
                                typed(&mutation.params).map_err(|refused| {
                                    Unperformed::Refused(refusal_to_error(refused))
                                })?;
                            // A reader whose history has a bound sends back the number it was
                            // shown, and the store keeps the log's own.
                            //
                            // A store that is no longer this daemon's cannot be asked, here or
                            // for the record of the action, so it is told as the lookups are.
                            let cursor = match store
                                .numbering(actor, viewer, params.session_id)
                                .map_err(|source| {
                                    Unperformed::Store(kr_attention::Error::ActionUnreadable {
                                        source: Box::new(source),
                                    })
                                })? {
                                None => params.acknowledged_cursor.get(),
                                Some(numbering) => numbering
                                    .cursor(params.acknowledged_cursor.get())
                                    .ok_or_else(|| {
                                        Unperformed::Refused(ControllerError::InvalidArgument(
                                            CURSOR_NOT_TAKEN.to_owned(),
                                        ))
                                    })?,
                            };
                            Mutation::Visit {
                                viewer,
                                session_id: params.session_id,
                                cursor,
                                views: params.views,
                            }
                        }
                        _ => {
                            return Err(Unperformed::Refused(ControllerError::InvalidArgument(
                                format!("{} is not a mutation this group serves", method.as_str()),
                            )));
                        }
                    };
                    store
                        .perform(&key, change, reading, admit, encode)
                        .map_err(Unperformed::Store)
                });
                performed.map_err(|unperformed| match unperformed {
                    Unperformed::Refused(error) => error,
                    // The store could not be asked what it holds of this action, which a copy that
                    // passed the door with no record meets when the store fails before its write:
                    // an earlier copy may have been performed, so nothing is told a transient word.
                    Unperformed::Store(kr_attention::Error::ActionUnreadable { .. }) => {
                        found.store(true, std::sync::atomic::Ordering::Release);
                        ControllerError::record_unreadable("attention actions")
                    }
                    Unperformed::Store(error) => lapsed
                        .borrow_mut()
                        .take()
                        .unwrap_or_else(|| store_error(error)),
                })
            })
            .await;
        if found.load(std::sync::atomic::Ordering::Acquire) {
            *copied = true;
        }
        let performed = performed.map_err(|error| error.to_protocol_error())?;
        // A window change moves the next timer; the maintenance loop works it out again.
        self.wake.notify_one();
        let answer = match performed {
            Performed::Done(answer) => result_of(&answer, reading),
            Performed::Retained(record) => {
                *copied = true;
                decode_answer(&record.answer)
            }
        };
        answer.and_then(|answer| self.shown_answer(caller, actor, mutation, method, answer))
    }

    /// Writes the answer to an acknowledgement of a visit or of a review in the numbers its caller
    /// is shown; any other answer is the one the record holds.
    fn shown_answer(
        &self,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        answer: ParamsValue,
    ) -> Answer<ParamsValue> {
        match method {
            Method::VisitAcknowledge => self.shown_visit(caller, actor, mutation, answer),
            Method::ReviewAcknowledge => self.shown_review(caller, mutation, answer),
            _ => Ok(answer),
        }
    }

    /// Writes the answer to a review's acknowledgement in the numbers its caller is shown.
    ///
    /// The store and every record of an answer keep the host's own numbers, so a repeat of the
    /// action under a later bound is shown that bound's numbers. `caller` carries the first
    /// version each change set's history reaches. A change set whose recorded version lies below
    /// the first one the repeating caller's history reaches is answered as a subject the host
    /// never held, as a first request for it would be.
    fn shown_review(
        &self,
        caller: &Caller,
        mutation: &MutationRequest,
        answer: ParamsValue,
    ) -> Answer<ParamsValue> {
        let params: ReviewAcknowledgeParams = typed(&mutation.params)?;
        let mut result: ReviewAcknowledgeResult = typed(&answer)?;
        let shown = {
            let store = self.store()?;
            let engine = store.engine().map_err(refusal)?;
            caller.view(|viewer| {
                kr_attention::review::shown_review(
                    viewer,
                    engine.key_secret(),
                    result.review.clone(),
                )
            })
        };
        let Some(review) = shown else {
            return Err(unknown_subject(&params.subject));
        };
        result.review = review;
        encode(&result)
    }

    /// Writes the answer to a visit's acknowledgement in the numbers its caller is shown.
    ///
    /// The store and every record of an answer keep the log's own cursor, so a repeat of the action
    /// under a later bound is shown that bound's numbers.
    fn shown_visit(
        &self,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        answer: ParamsValue,
    ) -> Answer<ParamsValue> {
        let params: VisitAcknowledgeParams = typed(&mutation.params)?;
        let numbering = {
            let store = self.store()?;
            caller
                .view(|viewer| store.numbering(actor, viewer, params.session_id))
                .map_err(refusal)?
        };
        let Some(numbering) = numbering else {
            return Ok(answer);
        };
        let mut result: VisitAcknowledgeResult = typed(&answer)?;
        result.acknowledged_cursor = U64::new(numbering.shown(result.acknowledged_cursor.get()));
        encode(&result)
    }

    /// Stops the next action of this group once its admission has been asked and stood, before
    /// it takes the store, for this host's own tests.
    ///
    /// The action holds the daemon's registry there, as it does across its whole write. Returns
    /// the end that says the action has arrived, and the end that lets it go. The pause fires
    /// once.
    #[cfg(feature = "testing")]
    pub fn pause_before_store(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.before_store.arm()
    }

    /// Stops the next pass that decides announcements once it holds the privacy state's read side,
    /// before it decides, for this host's own tests.
    ///
    /// Returns the end that says the pass has arrived, and the end that lets it go. The pause
    /// fires once.
    #[cfg(feature = "testing")]
    pub fn pause_after_privacy_read(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.after_privacy_read.arm()
    }

    /// Performs one mutation of this group and returns the frame it answers with.
    pub async fn write_frame(
        &self,
        controller: &crate::service::Controller,
        caller: &Caller,
        actor: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        carried: &crate::authority::AdmittedMutation,
    ) -> Given<ControlFrame> {
        self.write(controller, caller, actor, mutation, method, carried)
            .await
            .map(|answer| frame(mutation.request_id, answer))
    }

    // ----- Links ---------------------------------------------------------------------------

    /// Starts reading one live session's sources at the worker given.
    ///
    /// A session already being read is read from this worker from now on: a link to the one before
    /// it stops, a connection still being made to it is given up, and the next is made here.
    pub fn watch(self: &Arc<Self>, reach: Arc<dyn Reach>, worker: KnownWorker) {
        let session_id = worker.descriptor.session_id;
        {
            // With the store held, as a closure holds it: a page being taken from the link this
            // replaces is taken, certificate and all, before the link and its certificate go, and
            // one read after this finds its link gone.
            let _store = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut guard = self.origins();
            let origins = &mut *guard;
            origins.closing.remove(&session_id);
            match origins.workers.get_mut(&session_id) {
                Some(watched) if watched.worker == worker => {}
                Some(watched) => {
                    watched.worker = worker;
                    watched.revision = watched.revision.wrapping_add(1);
                    watched.replaced.notify_waiters();
                    if let Some(link) = origins.links.remove(&session_id) {
                        link.close();
                    }
                    origins.certified.remove(&session_id);
                }
                None => {
                    origins.workers.insert(
                        session_id,
                        Watched {
                            worker,
                            revision: 0,
                            replaced: Arc::new(tokio::sync::Notify::new()),
                        },
                    );
                }
            }
            if !origins.watched.insert(session_id) {
                return;
            }
        }
        let module = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut pause = FIRST_RELINK;
            loop {
                let Some(held) = module.upgrade() else {
                    return;
                };
                let Some((revision, worker, replaced)) =
                    held.origins().workers.get(&session_id).map(|watched| {
                        (
                            watched.revision,
                            watched.worker.clone(),
                            Arc::clone(&watched.replaced),
                        )
                    })
                else {
                    return;
                };
                drop(held);
                // Taken before the connection is made, so a newer worker named while it is being
                // made gives it up at once. One named before this was taken shows as a revision
                // that no longer holds when the link would be put in place.
                let notified = replaced.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let connected = tokio::select! {
                    biased;
                    () = &mut notified => {
                        pause = FIRST_RELINK;
                        continue;
                    }
                    connected = tokio::time::timeout(CONNECT_WAIT, reach.connect(&worker)) => {
                        connected.ok().and_then(std::result::Result::ok)
                    }
                };
                if let Some(client) = connected {
                    pause = FIRST_RELINK;
                    Self::serve_link(&module, session_id, revision, client).await;
                }
                tokio::time::sleep(pause).await;
                pause = (pause * 2).min(MAX_RELINK);
            }
        });
    }

    /// Reads one session's pages over an open connection until it fails, the session ends, or a
    /// newer worker is named for it.
    async fn serve_link(
        module: &std::sync::Weak<Self>,
        session_id: SessionId,
        revision: u64,
        client: BoundLink,
    ) {
        let (reader, writer, _acknowledgement) = client.into_halves();
        let link = Arc::new(Link::new(writer, session_id, module.clone()));
        // A session's notices are known by fingerprints under its key, and a link that cannot have
        // the key reads nothing until it can. A connection made to a worker the daemon has since
        // replaced is not put in place.
        let Some(fingerprint_key) = module.upgrade().and_then(|held| {
            let key = held.fingerprint_key(session_id).ok()?;
            let mut origins = held.origins();
            if origins
                .workers
                .get(&session_id)
                .is_none_or(|watched| watched.revision != revision)
            {
                return None;
            }
            origins.links.insert(session_id, Arc::clone(&link));
            Some(key)
        }) else {
            link.close();
            return;
        };
        // Read only once the link is in place: the worker's first frame states its privacy fence,
        // and a statement is applied only from the link that speaks for its session.
        let reading = tokio::spawn(Link::read_loop(Arc::clone(&link), reader));
        let mut behind = false;
        // The module is held for each step and let go of across the wait, so a module its owner
        // has let go of goes, with its store's claim, while a request is held.
        while let Some((cursors, wait)) = module.upgrade().and_then(|held| {
            if !held.origins().watched.contains(&session_id) {
                return None;
            }
            let cursors = held.cursors(session_id).ok()?;
            let wait = if behind {
                0
            } else {
                held.page_wait(session_id)
            };
            Some((cursors, wait))
        }) {
            let Some(held) = module.upgrade() else {
                break;
            };
            let recorded = held.recorded_generation(session_id).await;
            drop(held);
            let request_id = next_request();
            let request = AttentionSourcesRequest {
                request_id,
                questions_after: U64::new(cursors.questions),
                approvals_after: U64::new(cursors.approvals),
                host_events_after: U64::new(cursors.host_events),
                receipts_after: U64::ZERO,
                max_records: U64::new(PAGE_RECORDS),
                wait_ms: U64::new(wait),
                fingerprint_key: SecretBytes32::from_bytes(fingerprint_key),
                recorded_generation: Nullable(recorded.map(U64::new)),
                // The daemon names no form of an item until a worker states the offer capability.
                item_forms: false,
            };
            let answered = link
                .ask(
                    ControlFrame::AttentionSources(request),
                    request_id,
                    Duration::from_millis(wait) + PAGE_GRACE,
                )
                .await;
            let Some(ControlFrame::AttentionSourcePage(page)) = answered else {
                break;
            };
            let Some(held) = module.upgrade() else {
                break;
            };
            match held.take_page(session_id, &link, cursors, &page).await {
                Ok(Taken::Complete) => behind = false,
                Ok(Taken::Partial) => behind = true,
                Ok(Taken::Stale) | Err(_) => break,
            }
        }
        if let Some(held) = module.upgrade() {
            let mut origins = held.origins();
            if origins
                .links
                .get(&session_id)
                .is_some_and(|linked| Arc::ptr_eq(linked, &link))
            {
                origins.links.remove(&session_id);
                // A link that stopped certifies nothing more, and this session's timers wait for
                // the next one.
                origins.certified.remove(&session_id);
            }
        }
        link.close();
        reading.abort();
    }

    /// Returns how long a live session's request may be held: until its next timer, and no
    /// longer than a worker holds one.
    fn page_wait(&self, session_id: SessionId) -> u64 {
        let reading = self.reading();
        let next = self.store().ok().and_then(|store| {
            store
                .next_deadline_of(&Origin::Session(session_id), reading)
                .ok()
                .flatten()
        });
        next.map_or(MAX_ATTENTION_SOURCE_WAIT_MS, |due| {
            due.saturating_sub(reading.continuous_ms)
                .min(MAX_ATTENTION_SOURCE_WAIT_MS)
        })
    }

    /// Returns where the store has read one session's three sources.
    fn cursors(&self, session_id: SessionId) -> Answer<Cursors> {
        let store = self.store()?;
        let engine = store.engine().map_err(refusal)?;
        let origin = Origin::Session(session_id);
        let read = |source| engine.consumed(origin, source).unwrap_or_default();
        Ok(Cursors {
            questions: read(AttentionSource::Questions),
            approvals: read(AttentionSource::Approvals),
            host_events: read(AttentionSource::HostEvents),
        })
    }

    /// Returns the offset the versions of one change set are shown by to a device whose history
    /// reaches back to `bound` milliseconds, drawn from the store's own secret.
    ///
    /// # Errors
    ///
    /// Returns the refusal for a store that cannot be asked.
    pub fn change_set_offset(
        &self,
        change_set_id: kr_protocol::ids::ChangeSetId,
        bound: u64,
    ) -> Answer<u64> {
        let store = self.store()?;
        let engine = store.engine().map_err(refusal)?;
        Ok(engine.key_secret().change_set_offset(change_set_id, bound))
    }

    /// Returns the caller with the first version of each change set that its history reaches, for
    /// a request that is shown review subjects: the one `subject` names, or, when none is named,
    /// every change set of a subject the caller may see by the session and the date.
    ///
    /// When `sent` is the number a device sends back for the version of a change set's subject, the
    /// version it stands for is also read: it is held when its record exists and lies inside the
    /// grant, for the environment, the session and the date, as a read of the version is judged. A
    /// number inside a gap of the versions shown stands for a version that never was, or one the
    /// grant does not reach, and is held for neither.
    ///
    /// The table is read before the attention store is held, from the change-set service, so that
    /// nothing in the hold reads the change-set store and no lock is taken from the one to the
    /// other. It holds one entry for each distinct change set that a request names, which is at
    /// most the number of change sets with a review subject, and each entry is one read of that
    /// change set's retained dates, which the service keeps and scans again only after another
    /// writer changed them, and at most one read of a version's record. A subject recorded after
    /// the table was read is shown from the next request; a change set without an entry shows
    /// none.
    ///
    /// # Errors
    ///
    /// Returns the refusal for a store that cannot be asked or a read that did not finish.
    pub(crate) async fn with_floors(
        &self,
        caller: &Caller,
        session: Option<SessionId>,
        subject: Option<&ReviewSubject>,
        sent: Option<u64>,
    ) -> Answer<Caller> {
        let Some(bound) = caller.view(|viewer| viewer.numbering_bound()) else {
            return Ok(caller.clone());
        };
        let wanted: BTreeSet<kr_protocol::ids::ChangeSetId> = match subject {
            Some(ReviewSubject::ChangeSet { change_set_id, .. }) => {
                BTreeSet::from([*change_set_id])
            }
            Some(ReviewSubject::CompletedTurn { .. }) => BTreeSet::new(),
            None => {
                let store = self.store()?;
                let reviews = store.reviews().map_err(refusal)?;
                caller.view(|viewer| reviews.candidate_change_sets(viewer, session))
            }
        };
        // The version a number sent back stands for, which is the number less the offset its
        // change set's versions are shown by.
        let sent = match (subject, sent) {
            (Some(ReviewSubject::ChangeSet { change_set_id, .. }), Some(sent)) => self
                .change_set_offset(*change_set_id, bound)
                .ok()
                .and_then(|offset| sent.checked_sub(offset))
                .map(|version| (*change_set_id, version)),
            _ => None,
        };
        let scope = caller.version_scope();
        let service = self
            .change_set_service
            .get()
            .and_then(std::sync::Weak::upgrade);
        let (table, held) = tokio::task::spawn_blocking(move || {
            let table = wanted
                .into_iter()
                .map(|change_set_id| {
                    let floor = service.as_ref().and_then(|service| {
                        service
                            .reach_floor(change_set_id, TimestampMs::new(bound))
                            .ok()
                            .flatten()
                            .map(|version| version.get())
                    });
                    (change_set_id, floor)
                })
                .collect::<BTreeMap<_, _>>();
            let held = sent
                .filter(|(change_set_id, version)| {
                    service
                        .as_ref()
                        .zip(scope.as_ref())
                        .is_some_and(|(service, scope)| {
                            crate::changeset::version_in_scope(
                                service,
                                *change_set_id,
                                Some(kr_protocol::ids::ChangeSetVersion::new(*version)),
                                scope,
                            )
                            .is_ok()
                        })
                })
                .into_iter()
                .collect::<BTreeSet<_>>();
            (table, held)
        })
        .await
        .map_err(|_| {
            ProtocolError::new(
                ErrorCode::OutcomeUnknown,
                "this host could not read the versions this caller's history reaches",
            )
        })?;
        Ok(caller.with_floors_table(table, held))
    }

    /// Returns the key one session's fingerprints are made under, derived from the store's own
    /// secret so it is the same for the session whenever it is asked for.
    fn fingerprint_key(&self, session_id: SessionId) -> Answer<[u8; 32]> {
        let store = self.store()?;
        let engine = store.engine().map_err(refusal)?;
        Ok(*engine
            .key_secret()
            .fingerprint(&format!("attention fingerprint key|{session_id}"))
            .as_bytes())
    }

    /// Feeds one page to the store and decides what it lets the store decide.
    ///
    /// The page is taken only from the link that speaks for the session now. The store is held from
    /// that look to the last write, and a closure or a replacement takes the store before it takes
    /// the link away, so a page read before either is applied before it, and one read after is not
    /// applied at all.
    async fn take_page(
        self: &Arc<Self>,
        session_id: SessionId,
        link: &Arc<Link>,
        cursors: Cursors,
        page: &AttentionSourcePage,
    ) -> Answer<Taken> {
        self.note_signal_rows(session_id, page);
        let events = events_of(session_id, page);
        let complete = cursors.reached_by(page);
        let built_at_boot_ms = page.built_at_boot_ms.get();
        let output_floor = page.output_floor.0.map(|floor| floor.get());
        if events.is_empty()
            && complete
            && self.certify_quietly(session_id, link, built_at_boot_ms, output_floor)
        {
            return Ok(Taken::Complete);
        }
        let link = Arc::clone(link);
        let taken = self
            .deciding_on_the_blocking_pool(move |module, reading| -> Answer<Taken> {
                let mut store = module.store()?;
                if !module
                    .origins()
                    .links
                    .get(&session_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &link))
                {
                    return Ok(Taken::Stale);
                }
                store.rebuild(&events, reading).map_err(refusal)?;
                let certified = {
                    let mut origins = module.origins();
                    if complete {
                        let certified = origins.certified.entry(session_id).or_insert(0);
                        *certified = (*certified).max(built_at_boot_ms);
                    }
                    if let Some(floor) = output_floor {
                        origins.output_floor.insert(session_id, floor);
                    }
                    Certificates::of(&origins)
                };
                store
                    .tick(reading, &|origin| certified.at(origin))
                    .map_err(refusal)?;
                Ok(if complete {
                    Taken::Complete
                } else {
                    Taken::Partial
                })
            })
            .await
            .ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::StorageUnavailable,
                    "the pass over a session's page was stopped",
                )
            })??;
        // A certificate that moved may let a timer be decided that the maintenance loop had put
        // aside.
        if !matches!(taken, Taken::Stale) {
            self.wake.notify_one();
        }
        Ok(taken)
    }

    /// Takes a complete page that carries no record from the session's link, when nothing the page
    /// could let the store decide is waiting, and reports whether it did.
    ///
    /// An idle session's worker answers its held request with such a page every thirty seconds. The
    /// page's whole effect is the certificate it gives the session's origin, and a certificate
    /// matters only to a timer of that origin the store has not yet decided: with none, nothing
    /// that a tick would decide depends on it, so the page is neither written nor ticked nor does
    /// it wake the maintenance loop. The store's claim on its file is refreshed by the maintenance
    /// loop's own writes, at least once a minute.
    ///
    /// It answers `false`, and the page takes the full path, when the link is not the session's
    /// current one, when the origin has a timer or an item nobody has decided about, when the inbox
    /// is over its bound (a tick shrinks it), and when the store or the engine cannot be read.
    fn certify_quietly(
        &self,
        session_id: SessionId,
        link: &Arc<Link>,
        built_at_boot_ms: u64,
        output_floor: Option<u64>,
    ) -> bool {
        let reading = self.reading();
        // Taken in the order the full path takes them: the store, then the origins.
        let Ok(store) = self.store() else {
            return false;
        };
        let waiting = !matches!(
            store.next_deadline_of(&Origin::Session(session_id), reading),
            Ok(None)
        );
        let within_bound = store.engine().is_ok_and(|engine| {
            u64::try_from(engine.items().count())
                .is_ok_and(|held| held <= MAX_RETAINED_ATTENTION_ITEMS)
        });
        if waiting || !within_bound {
            return false;
        }
        let mut origins = self.origins();
        if !origins
            .links
            .get(&session_id)
            .is_some_and(|current| Arc::ptr_eq(current, link))
        {
            return false;
        }
        let certified = origins.certified.entry(session_id).or_insert(0);
        *certified = (*certified).max(built_at_boot_ms);
        if let Some(floor) = output_floor {
            origins.output_floor.insert(session_id, floor);
        }
        true
    }

    fn certificates(&self) -> Certificates {
        Certificates::of(&self.origins())
    }

    // ----- Sessions that end -----------------------------------------------------------------

    /// Finishes a session whose closure this daemon has recorded.
    ///
    /// The link stops. A closure over a worker this host could not confirm had ended marks every
    /// source of the session as a gap with no known end and ends nothing. Otherwise the journal is
    /// read to the end and the session's live conditions end; a journal that cannot be read is a gap
    /// with no known end in every source, and then the session ends too. What the store cannot
    /// write now is kept and tried again by the maintenance loop; the session stays closing until
    /// it is finished.
    pub async fn session_closed(self: &Arc<Self>, reach: &dyn Reach, session_id: SessionId) {
        self.session_closed_at(reach, session_id, kr_ipc::clock::boot_elapsed_ms())
            .await;
    }

    /// [`Self::session_closed`] at the reading `now_ms` of the continuous clock.
    async fn session_closed_at(
        self: &Arc<Self>,
        reach: &dyn Reach,
        session_id: SessionId,
        now_ms: u64,
    ) {
        {
            // With the store held, so a page being applied finishes first and a page read after
            // this finds its link gone.
            let _store = self
                .store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut origins = self.origins();
            origins.watched.remove(&session_id);
            origins.workers.remove(&session_id);
            origins.certified.remove(&session_id);
            // Under the store lock with the link, so no take sees the link gone and the closure not
            // begun: a request that names the session from elsewhere is held from here.
            origins.ended.insert(session_id);
            if let Some(link) = origins.links.remove(&session_id) {
                link.close();
            }
        }
        let unaccounted = reach.unaccounted(session_id).await;
        if unaccounted {
            // Under the release lock, so a response already put together for the session, and a
            // write already part way through, releases nothing more of its text from here on.
            self.release
                .write()
                .await
                .entry(session_id)
                .or_default()
                .unaccounted = true;
        }
        self.finish(reach, session_id, unaccounted, now_ms);
    }

    /// Finishes a closed session as far as the store can now, and keeps it for the next pass when
    /// it cannot. A session whose journal is held back waits longer after each try that finds it
    /// so, up to [`CLOSURE_RETRY_MAX`]; while it waits its items are held back as they are while
    /// its closure is under way. One whose journal fails to migrate waits the same way, and is
    /// finished with gaps, as for a journal that cannot be read, when [`FAILED_MIGRATION_TRIES`]
    /// tries have found it so.
    fn finish(&self, reach: &dyn Reach, session_id: SessionId, unaccounted: bool, now_ms: u64) {
        if self.finalised(session_id) {
            let mut origins = self.origins();
            origins.closing.remove(&session_id);
            origins.ended.remove(&session_id);
            origins.unfinished.remove(&session_id);
            origins.held_back.remove(&session_id);
            origins.lifted.remove(&session_id);
            return;
        }
        // Taken out here and put back only by a try that finds the journal held back again, so a
        // session whose hold has lifted keeps no wait. A read that opens the journal after this
        // point lifts the hold too, and is told of by `lifted`.
        let earlier = {
            let mut origins = self.origins();
            origins.lifted.remove(&session_id);
            origins.held_back.remove(&session_id)
        };
        let finished = if unaccounted {
            // Marked first, so no text is served for the session from here on.
            self.origins().unaccounted.insert(session_id);
            self.gaps_without_end(session_id)
        } else {
            // Only now is the journal the session's last word, and only now is its text read from
            // it.
            self.origins().closing.insert(session_id);
            let read = match reach.closed_journal(session_id) {
                ClosedJournal::Open(journal) => self.read_to_the_end(session_id, &journal),
                ClosedJournal::HeldBack => Err(Unfinished::HeldBack),
                ClosedJournal::Failing => Err(Unfinished::Failing),
                ClosedJournal::Unreadable => Err(Unfinished::Journal),
            };
            match read {
                Ok(()) => self.finalise(session_id),
                Err(Unfinished::Journal) => self
                    .gaps_without_end(session_id)
                    .and_then(|()| self.finalise(session_id)),
                Err(Unfinished::Store(error)) => Err(error),
                Err(waiting @ (Unfinished::HeldBack | Unfinished::Failing)) => {
                    let failed = matches!(waiting, Unfinished::Failing);
                    let failures = earlier
                        .map_or(0, |held| held.failures)
                        .saturating_add(u32::from(failed));
                    let mut origins = self.origins();
                    let lifted = origins.lifted.remove(&session_id);
                    if !lifted && failed && failures >= FAILED_MIGRATION_TRIES {
                        // The migration failed on every try the store makes, so the journal is
                        // taken for one that cannot be read.
                        drop(origins);
                        let finished = self
                            .gaps_without_end(session_id)
                            .and_then(|()| self.finalise(session_id));
                        if finished.is_err() {
                            // The store could not take the gaps: the tries are used up all the
                            // same, and the next look ends it as soon as it finds the migration
                            // failing, with no new set of tries.
                            let holds = earlier.map_or(0, |held| held.holds).saturating_add(1);
                            self.origins().held_back.insert(
                                session_id,
                                Held {
                                    holds,
                                    failures,
                                    not_before_ms: now_ms.saturating_add(
                                        u64::try_from(CLOSURE_RETRY.as_millis())
                                            .unwrap_or(u64::MAX),
                                    ),
                                },
                            );
                        }
                        finished
                    } else {
                        if lifted {
                            // A read opened the journal while this try was finding it held back:
                            // the hold is over, and a wait put back now would outlast it. The
                            // session is due at once, and the loop is woken for it.
                            self.wake.notify_one();
                        } else {
                            let holds = earlier.map_or(0, |held| held.holds).saturating_add(1);
                            let wait = u64::try_from(held_back_wait(holds).as_millis())
                                .unwrap_or(u64::MAX);
                            origins.held_back.insert(
                                session_id,
                                Held {
                                    holds,
                                    failures,
                                    not_before_ms: now_ms.saturating_add(wait),
                                },
                            );
                        }
                        Err(ProtocolError::new(
                            ErrorCode::StorageUnavailable,
                            "a closed session's journal cannot be brought forward yet",
                        ))
                    }
                }
            }
        };
        let changed = {
            let mut origins = self.origins();
            if finished.is_ok() {
                origins.unfinished.remove(&session_id);
                origins.closing.remove(&session_id);
                origins.ended.remove(&session_id);
                origins.lifted.remove(&session_id);
                true
            } else {
                // A session newly left unfinished wakes the loop that retries it. One that failed
                // again is already on the loop's schedule, and waking the loop for it would retry
                // it at once, again and again, rather than after the pause a retry waits.
                origins.unfinished.insert(session_id)
            }
        };
        if changed {
            self.wake.notify_one();
        }
    }

    /// Ends the wait of a closing session whose journal a read has just opened, and wakes the
    /// loop that tries it again, so the session is finished by the next pass and not at the end of
    /// a wait that outlasted its hold. A session that is not closing has no wait.
    fn lift_the_wait(&self, session_id: SessionId) {
        let lifted = {
            let mut origins = self.origins();
            if origins.closing.contains(&session_id) {
                origins.held_back.remove(&session_id);
                origins.lifted.insert(session_id);
                true
            } else {
                false
            }
        };
        if lifted {
            self.wake.notify_one();
        }
    }

    /// Tries again to finish every closed session the store could not finish before.
    async fn finish_again(&self, reach: &dyn Reach) {
        self.finish_again_at(reach, kr_ipc::clock::boot_elapsed_ms())
            .await;
    }

    /// [`Self::finish_again`] at the reading `now_ms` of the continuous clock: a session whose
    /// journal is held back is left until its wait has passed.
    async fn finish_again_at(&self, reach: &dyn Reach, now_ms: u64) {
        let unfinished: Vec<SessionId> = {
            let origins = self.origins();
            origins
                .unfinished
                .iter()
                .copied()
                .filter(|session_id| {
                    origins
                        .held_back
                        .get(session_id)
                        .is_none_or(|held| held.not_before_ms <= now_ms)
                })
                .collect()
        };
        for session_id in unfinished {
            let unaccounted = reach.unaccounted(session_id).await;
            self.finish(reach, session_id, unaccounted, now_ms);
        }
    }

    /// How long the maintenance loop may wait before a closed session the store could not finish
    /// is due to be tried again.
    fn closure_retry_wait(&self, now_ms: u64) -> Duration {
        let origins = self.origins();
        origins
            .unfinished
            .iter()
            .map(|session_id| {
                origins
                    .held_back
                    .get(session_id)
                    .map_or(CLOSURE_RETRY, |held| {
                        Duration::from_millis(held.not_before_ms.saturating_sub(now_ms))
                            .max(Duration::from_millis(50))
                    })
            })
            .min()
            .unwrap_or(MAINTENANCE)
    }

    /// Reads a closed session's journal from the store's cursors to the head of every source.
    fn read_to_the_end(
        &self,
        session_id: SessionId,
        journal: &kr_worker::journal::Journal,
    ) -> std::result::Result<(), Unfinished> {
        let key = self
            .fingerprint_key(session_id)
            .map_err(Unfinished::Store)?;
        loop {
            let cursors = self.cursors(session_id).map_err(Unfinished::Store)?;
            let request = AttentionSourcesRequest {
                request_id: RequestId::new(0),
                questions_after: U64::new(cursors.questions),
                approvals_after: U64::new(cursors.approvals),
                host_events_after: U64::new(cursors.host_events),
                receipts_after: U64::ZERO,
                max_records: U64::new(PAGE_RECORDS),
                wait_ms: U64::ZERO,
                fingerprint_key: SecretBytes32::from_bytes(key),
                // A journal read after the closure: no worker is left to answer for a generation.
                recorded_generation: Nullable::null(),
                item_forms: false,
            };
            let page = kr_worker::attention_source::page(journal, &request, 0, usize::MAX, true)
                .map_err(|_| Unfinished::Journal)?;
            self.note_signal_rows(session_id, &page);
            let events = events_of(session_id, &page);
            let done = cursors.reached_by(&page);
            let reading = self.reading();
            self.store()
                .map_err(Unfinished::Store)?
                .rebuild(&events, reading)
                .map_err(|error| Unfinished::Store(refusal(error)))?;
            if done {
                return Ok(());
            }
            // A page that moved neither cursor would be read again for ever. What the store will
            // not take from the journal is as good as what the journal cannot give.
            if self.cursors(session_id).map_err(Unfinished::Store)? == cursors {
                return Err(Unfinished::Journal);
            }
        }
    }

    /// Marks every source of a session as a gap with no known end.
    ///
    /// Every source: the three a link reads, and any other the store holds records of for the
    /// session, so each of the session's unresolved items is uncertain afterwards.
    fn gaps_without_end(&self, session_id: SessionId) -> Answer<()> {
        let origin = Origin::Session(session_id);
        let mut store = self.store()?;
        let sources = {
            let engine = store.engine().map_err(refusal)?;
            let mut sources: BTreeMap<AttentionSource, u64> = [
                (AttentionSource::Questions, 0),
                (AttentionSource::Approvals, 0),
                (AttentionSource::HostEvents, 0),
            ]
            .into_iter()
            .collect();
            for ((of, source), consumed) in engine.all_consumed() {
                if *of == origin {
                    sources.insert(*source, *consumed);
                }
            }
            sources
        };
        for (source, consumed) in sources {
            store
                .note_gap(origin, source, consumed.saturating_add(1), None)
                .map_err(refusal)?;
        }
        Ok(())
    }

    /// Ends a closed session's live conditions in the store.
    fn finalise(&self, session_id: SessionId) -> Answer<()> {
        let reading = self.reading();
        self.store()?
            .finalise(session_id, reading)
            .map(|_| ())
            .map_err(refusal)
    }

    /// Returns every session the store holds anything of that has not ended.
    pub fn open_sessions(&self) -> Vec<SessionId> {
        let Ok(store) = self.store() else {
            return Vec::new();
        };
        let Ok(engine) = store.engine() else {
            return Vec::new();
        };
        let mut sessions: BTreeSet<SessionId> = engine
            .all_consumed()
            .keys()
            .filter_map(|(origin, _)| origin.session())
            .collect();
        sessions.extend(engine.items().filter_map(|item| item.origin.session()));
        sessions
            .into_iter()
            .filter(|session_id| !engine.is_finalised(&Origin::Session(*session_id)))
            .collect()
    }

    /// Whether the store is reading a session's sources at its worker. For this crate's own tests.
    #[cfg(test)]
    pub(crate) fn watching(&self, session_id: SessionId) -> bool {
        self.origins().watched.contains(&session_id)
    }

    /// Whether the store has finished with a closed session. For this crate's own tests.
    #[cfg(test)]
    pub(crate) fn finished_with(&self, session_id: SessionId) -> bool {
        self.finalised(session_id)
    }

    // ----- The workflow journal's alerts ----------------------------------------------------

    /// Reads the workflow journal's attention records for as long as the module is held: one pass
    /// now, and then one each time the journal changes and holds a record the store has not read.
    ///
    /// A change to the journal that brings no such record (a workflow's subscription, a position
    /// another reader moved) costs one look at the journal and no pass: every pass reads the host's
    /// clock, and a host at rest reads it when something chose to. The first pass has run when this
    /// returns, so a daemon that waits for it at its start has put right whatever the last daemon
    /// left between the store and the journal before it serves anything. After a pass that stopped
    /// short the next is made after `AUTOMATION_EVERY`. A second call starts nothing further.
    pub async fn consume_automation(self: &Arc<Self>, journal: Arc<WorkflowStore>) {
        if self.automation_started.set(()).is_err() {
            return;
        }
        // Taken, and marked as seen, before the first pass reads the journal.
        let mut changes = journal.changes();
        changes.borrow_and_update();
        let taken = self.take_automation(&journal).await;
        let mut clean = taken.is_ok();
        self.report_automation(taken);
        #[cfg(test)]
        self.automation_passes.fetch_add(1, Ordering::SeqCst);
        let module = Arc::downgrade(self);
        // The journal is held weakly: the module that owns it going ends the channel, and the
        // task with it.
        let journal = Arc::downgrade(&journal);
        let task = tokio::spawn(async move {
            loop {
                if clean {
                    if changes.changed().await.is_err() {
                        return;
                    }
                } else {
                    tokio::time::sleep(AUTOMATION_EVERY).await;
                }
                // Held for one pass and let go of across the wait, so a module its owner has let
                // go of goes, with its store's claim.
                let (Some(held), Some(journal)) = (module.upgrade(), journal.upgrade()) else {
                    return;
                };
                // Marked before the journal is looked at, so what is committed while it is read is
                // seen by the wait after it.
                changes.borrow_and_update();
                if clean && !held.automation_records_waiting(&journal).await {
                    continue;
                }
                let taken = held.take_automation(&journal).await;
                clean = taken.is_ok();
                held.report_automation(taken);
                #[cfg(test)]
                held.automation_passes.fetch_add(1, Ordering::SeqCst);
            }
        });
        *self
            .automation_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
    }

    /// Whether the workflow journal holds an attention record past the store's cursor, which a
    /// pass would read. Answers `true` when it cannot tell, so the pass is made and reports why.
    async fn automation_records_waiting(self: &Arc<Self>, journal: &Arc<WorkflowStore>) -> bool {
        let module = Arc::clone(self);
        let journal = Arc::clone(journal);
        tokio::task::spawn_blocking(move || {
            let Ok(cursor) = module.automation_cursor() else {
                return true;
            };
            match journal.events_after(cursor, ATTENTION_EVENTS, 1) {
                Ok(page) => !page.is_empty(),
                Err(_) => true,
            }
        })
        .await
        .unwrap_or(true)
    }

    /// Makes one pass over the workflow journal's attention records.
    ///
    /// # Errors
    ///
    /// Returns why the pass stopped short: the journal or the store could not be read or written.
    /// The journal is not told the store has read anything the store has not committed, and the
    /// next pass starts again from the store's own cursor.
    pub async fn take_automation(self: &Arc<Self>, journal: &Arc<WorkflowStore>) -> Answer<()> {
        let module = Arc::clone(self);
        let journal = Arc::clone(journal);
        match tokio::task::spawn_blocking(move || module.automation_pass(&journal)).await {
            Ok(taken) => taken,
            Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
            Err(_) => Err(ProtocolError::new(
                ErrorCode::StorageUnavailable,
                "the pass over the workflow journal was stopped",
            )),
        }
    }

    /// Reports a pass that stopped short, once for as long as passes keep stopping.
    fn report_automation(&self, taken: Answer<()>) {
        match taken {
            Ok(()) => self.automation_failing.store(false, Ordering::Relaxed),
            Err(error) => {
                if !self.automation_failing.swap(true, Ordering::Relaxed) {
                    eprintln!(
                        "kr-controller: the attention store could not take the workflow journal's \
                         alerts: {error}"
                    );
                }
            }
        }
    }

    /// One pass: the registration, the recovery a journal ahead of the store owes, the records past
    /// the store's cursor, and then the journal told how far the store has read.
    fn automation_pass(&self, journal: &WorkflowStore) -> Answer<()> {
        let _one = self
            .automation_pass
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Registering is idempotent, and it answers how far the journal has recorded this store as
        // having read. A record of an attention type leaves the journal only once every consumer
        // registered for its type has passed it.
        let recorded = journal
            .register_consumer(ATTENTION_CONSUMER, ATTENTION_EVENTS, kr_ipc::now_ms().get())
            .map_err(journal_error)?;
        let mut cursor = self.automation_cursor()?;
        if recorded > cursor {
            self.recover_automation(journal, cursor, recorded)?;
            cursor = recorded;
        }
        loop {
            // Taken before the read, so every record the journal committed by then is on this read
            // or an earlier one.
            let before = self.reading().continuous_ms;
            let page = journal
                .events_after(cursor, ATTENTION_EVENTS, AUTOMATION_PAGE)
                .map_err(journal_error)?;
            if let Some(last) = page.last() {
                let events = page
                    .iter()
                    .map(|event| automation_event(journal, event))
                    .collect::<kr_automation::Result<Vec<_>>>()
                    .map_err(journal_error)?;
                let reading = self.reading();
                self.store()?.rebuild(&events, reading).map_err(refusal)?;
                cursor = last.sequence;
            }
            if page.len() < AUTOMATION_PAGE {
                self.certify_environment(before)?;
                break;
            }
        }
        // Only after the store's commit, and on every pass that finds the store past what the
        // journal recorded, whether or not this pass read anything: a daemon that stopped between
        // the commit and this has it done by the next pass, with no later record needed.
        let consumed = self.automation_cursor()?;
        if consumed > recorded {
            journal
                .acknowledge(ATTENTION_CONSUMER, consumed)
                .map_err(journal_error)?;
        }
        Ok(())
    }

    /// Returns the number of the newest notice about its authority feed that the store has taken.
    ///
    /// # Errors
    ///
    /// Returns the store's refusal when it cannot be read.
    pub fn authority_cursor(&self) -> Answer<u64> {
        Ok(self
            .store()?
            .engine()
            .map_err(refusal)?
            .consumed(Origin::Environment, AttentionSource::Authority)
            .unwrap_or_default())
    }

    /// Returns how far the store has read the workflow journal's attention records.
    fn automation_cursor(&self) -> Answer<u64> {
        Ok(self
            .store()?
            .engine()
            .map_err(refusal)?
            .consumed(Origin::Environment, AttentionSource::Automation)
            .unwrap_or_default())
    }

    /// Reads again what the journal still keeps of a range the store has no record of reading, and
    /// feeds it with the whole range recorded as a gap and the cursor moved to its end, in one
    /// write.
    ///
    /// The journal records the store as having read through `through`, and the store's cursor
    /// stands at `from`: the store lost what it had written, or was put back to an earlier copy.
    /// Part of the range may have left the journal since, because a record every registered
    /// consumer has passed is not kept, so every unresolved automation item is uncertain afterwards.
    /// Nothing is written before the whole range has been read, so a pass that stops part way
    /// leaves the recovery to be done again, whole.
    fn recover_automation(&self, journal: &WorkflowStore, from: u64, through: u64) -> Answer<()> {
        let mut retained = Vec::new();
        let mut after = from;
        'reading: loop {
            let page = journal
                .events_after(after, ATTENTION_EVENTS, AUTOMATION_PAGE)
                .map_err(journal_error)?;
            for event in &page {
                if event.sequence > through {
                    break 'reading;
                }
                retained.push(automation_event(journal, event).map_err(journal_error)?);
                after = event.sequence;
            }
            if page.len() < AUTOMATION_PAGE {
                break;
            }
        }
        let reading = self.reading();
        self.store()?
            .recover_source(
                Origin::Environment,
                AttentionSource::Automation,
                &retained,
                through,
                reading,
            )
            .map_err(refusal)?;
        Ok(())
    }

    /// Records that the store has read every attention record the journal committed before `at`,
    /// and decides what the environment's items are owed when one of them has had nothing decided.
    ///
    /// A record read from the journal announces nothing by itself: the timer pass decides what an
    /// item it raised is owed, once a read has reached the end of the journal's records.
    fn certify_environment(&self, at: u64) -> Answer<()> {
        let ticked = self.deciding(|reading| -> Answer<bool> {
            let mut store = self.store()?;
            let certified = {
                let mut origins = self.origins();
                origins.environment_certified = Some(
                    origins
                        .environment_certified
                        .map_or(at, |earlier| earlier.max(at)),
                );
                Certificates::of(&origins)
            };
            let undecided =
                store.engine().map_err(refusal)?.items().any(|item| {
                    item.origin == Origin::Environment && item.since_notified.is_none()
                });
            if undecided {
                store
                    .tick(reading, &|origin| certified.at(origin))
                    .map_err(refusal)?;
            }
            Ok(undecided)
        })?;
        if ticked {
            self.wake.notify_one();
        }
        Ok(())
    }

    // ----- Maintenance -----------------------------------------------------------------------

    /// Runs the store's timers and its housekeeping for as long as the module is held, and finishes
    /// the closed sessions the store could not finish when they closed.
    pub fn maintain(self: &Arc<Self>, reach: Arc<dyn Reach>) {
        let module = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut forgot_at = 0_u64;
            loop {
                let Some(held) = module.upgrade() else {
                    return;
                };
                held.finish_again(reach.as_ref()).await;
                let Some((reading, forgot)) = held.tick_and_forget(forgot_at).await else {
                    return;
                };
                forgot_at = forgot;
                let mut wait = held
                    .next_decidable_deadline(reading)
                    .map_or(MAINTENANCE, |due| {
                        Duration::from_millis(due.saturating_sub(reading.continuous_ms))
                            .clamp(Duration::from_millis(50), MAINTENANCE)
                    });
                if !held.origins().unfinished.is_empty() {
                    wait = wait.min(held.closure_retry_wait(kr_ipc::clock::boot_elapsed_ms()));
                }
                if held.clock_owed.load(Ordering::Relaxed) {
                    wait = wait.min(CLOCK_WRITE_RETRY);
                }
                // The signal is taken before the module is let go of, so a change that wakes it
                // cannot fall between the look above and the wait; the module itself is not held
                // across the wait, so one its owner has let go of goes.
                let wake = Arc::clone(&held.wake);
                let notified = wake.notified();
                #[cfg(test)]
                held.maintenance_waits.send_modify(|waits| *waits += 1);
                drop(held);
                let _ = tokio::time::timeout(wait, notified).await;
            }
        });
    }

    /// Waits until the maintenance loop has been through its first pass, which asks the host
    /// whether its clock may be trusted to let a record go, and has gone into its wait.
    #[cfg(test)]
    pub(crate) async fn until_maintenance_has_waited(&self) {
        let mut waits = self.maintenance_waits.subscribe();
        let _ = waits.wait_for(|waits| *waits > 0).await;
    }

    /// Runs the store's timers once, and lets go of the action records that have outlived their
    /// retention when that is due: `forgotten_at` is the wall reading the last cutoff was counted
    /// from, and a pass is due an hour after it or whenever the clock reads before it. Returns the
    /// reading the pass decided under and the marker to pass on next, or `None` when the pool was
    /// shut down before the pass ran.
    pub(crate) async fn tick_and_forget(
        self: &Arc<Self>,
        forgotten_at: u64,
    ) -> Option<(HostReading, u64)> {
        self.deciding_on_the_blocking_pool(move |module, reading| {
            let mut forgot = forgotten_at;
            // Expired records are let go of only on a wall clock this host can prove, so a
            // rollback cannot make a live record look expired. The host is asked about the
            // reading this pass decided under, before the store is taken and never under it, and
            // only when a forgetting is due and the reading itself is proven.
            let asked = reading.wall_ms.get();
            // Due an hour after the last forgetting, and at once when the clock reads before it:
            // a clock the owner established again after a correction is not waited for until it
            // catches up with a reading the correction took back.
            let due = asked < forgot || asked - forgot > FORGET_EVERY_MS;
            let permitted = due
                && reading.wall_proven
                && module
                    .clock
                    .get()
                    .is_some_and(|clock| clock.may_forget_at(asked));
            #[cfg(test)]
            module.after_the_clock_answer.wait();
            if let Ok(mut store) = module.store() {
                // Read with the store held: a closure and a replacement take the store before
                // they take a certificate away, so this tick never decides on one they took.
                let certified = module.certificates();
                let _ = store.tick(reading, &|origin| certified.at(origin));
                if permitted {
                    // The records go by a predicate over every row, so the final reading is taken
                    // with the store held and the store is held to the delete: no record can be
                    // stamped after a correction between the two, and the cutoff is counted from
                    // the earlier of the two readings, never later than the clock stands now.
                    let (held, owed) = module.reading_and_debt();
                    if held.wall_proven && !owed {
                        let counted = asked.min(held.wall_ms.get());
                        // The schedule moves to the reading the cutoff was counted from, and
                        // only once the records are gone.
                        if store
                            .forget_actions_before(counted.saturating_sub(ACTION_RETENTION_MS))
                            .is_ok()
                        {
                            forgot = counted;
                        }
                    }
                }
            }
            (reading, forgot)
        })
        .await
    }

    /// Returns the earliest timer the next tick could decide.
    ///
    /// A timer that has fallen due and whose origin has no certificate that reaches it waits for
    /// one, and a new certificate wakes the loop; counting it here would have the loop tick for
    /// nothing again and again.
    fn next_decidable_deadline(&self, reading: HostReading) -> Option<u64> {
        let store = self.store().ok()?;
        let certified = &self.certificates();
        let engine = store.engine().ok()?;
        let mut origins: BTreeSet<Origin> = engine
            .all_consumed()
            .keys()
            .map(|(origin, _)| *origin)
            .collect();
        origins.extend(engine.items().map(|item| item.origin));
        origins.insert(Origin::Environment);
        origins
            .into_iter()
            .filter_map(|origin| {
                let due = engine.next_deadline_of(&origin, reading)?;
                if due > reading.continuous_ms {
                    return Some(due);
                }
                let decidable = engine.is_finalised(&origin)
                    || certified.at(&origin).is_some_and(|at| at >= due);
                decidable.then_some(due)
            })
            .min()
    }
}

/// What became of a page the store was offered.
enum Taken {
    /// It reached the head of every source.
    Complete,
    /// It stopped short of a head, and the next page follows at once.
    Partial,
    /// Its link no longer speaks for the session, and nothing of it was taken.
    Stale,
}

/// Why a closed session's journal was not read to its end.
enum Unfinished {
    /// The journal could not be read: its sources become gaps with no known end.
    Journal,
    /// The store could not take what was read: the session is tried again later.
    Store(ProtocolError),
    /// The journal is of an earlier schema and cannot be brought forward yet: the session is tried
    /// again after a wait that grows with each try.
    HeldBack,
    /// The journal is of an earlier schema and bringing it forward failed: the session is tried
    /// again in the same way, a bounded number of times.
    Failing,
}

// ----- The link --------------------------------------------------------------------------------

/// Where a session's text is read from.
#[derive(Clone)]
enum TextOwner {
    /// The live worker, over its link.
    Link(Arc<Link>),
    /// The session's journal, once it has ended.
    Journal,
    /// Nowhere: the session serves no text now.
    Nobody,
}

/// One text request's answer, as it is being read.
enum TextAnswer {
    /// Asked of a live worker, on a task of its own.
    Asked(tokio::task::JoinHandle<Live>),
    /// What a live worker's answer already is, without asking.
    Live(Live),
    /// Read already, from a finished session's journal.
    Read(Option<Vec<Option<String>>>),
}

/// What a live worker answered to a request for text.
enum Live {
    /// Its text, with what the release of it is bound by.
    Text(Leased),
    /// A refusal that repeats: the text will not come from this worker.
    Refused,
    /// No answer in time, the link ending first, or a refusal the next request may cure: the text
    /// may come.
    Unanswered,
}

/// What a live worker's answer comes to for the text it is read for.
struct Settled {
    /// The texts it served.
    texts: Option<Vec<Option<String>>>,
    /// The generation and lease end of the answer, where it carried text.
    lease: Option<(Option<u64>, u64)>,
    /// Whether the worker left the request unanswered.
    unanswered: bool,
}

impl Live {
    fn settle(self) -> Settled {
        match self {
            Self::Text(leased) => Settled {
                texts: Some(leased.texts),
                lease: Some((leased.generation, leased.release_until)),
                unanswered: false,
            },
            Self::Refused => Settled {
                texts: None,
                lease: None,
                unanswered: false,
            },
            Self::Unanswered => Settled {
                texts: None,
                lease: None,
                unanswered: true,
            },
        }
    }
}

/// What reading the text of some records came to.
struct Texts {
    /// Each record's text, where its owner served one.
    served: Vec<(usize, Option<String>)>,
    /// What the release of the live answers is bound by.
    ticket: Ticket,
    /// Whether some text is absent for now rather than for good, so that a summary written
    /// without it would stand for its interval from then on.
    held_back: bool,
    /// The sessions whose live worker gave no usable answer: none in time, the link ending first,
    /// or a refusal the next request may cure.
    silent: BTreeSet<SessionId>,
}

/// A live worker's text answer: the texts, and what their release is bound by.
struct Leased {
    /// The generation the answer was decided under.
    generation: Option<u64>,
    /// When its lease ends.
    release_until: u64,
    texts: Vec<Option<String>>,
}

/// Pairs each record wanted with the text its owner answered, or none when it answered nothing.
fn serve(
    wanted: &[(usize, EventCursor)],
    answered: Option<Vec<Option<String>>>,
) -> Vec<(usize, Option<String>)> {
    let mut texts = answered.unwrap_or_default().into_iter();
    wanted
        .iter()
        .map(|(index, _)| (*index, texts.next().flatten()))
        .collect()
}

/// One connection to a session's worker, carrying the held page and the text requests beside it.
struct Link {
    /// The session the connection reads.
    session_id: SessionId,
    /// The module the worker's statements of its privacy fence are applied to.
    module: std::sync::Weak<AttentionModule>,
    writer: tokio::sync::Mutex<kr_ipc::client::LinkWriter>,
    waiters: std::sync::Mutex<BTreeMap<u64, tokio::sync::oneshot::Sender<ControlFrame>>>,
    closed: std::sync::atomic::AtomicBool,
    /// The latest statement applied from this link, which a statement has to come after.
    last_statement: std::sync::Mutex<Option<u64>>,
}

impl Link {
    fn new(
        writer: kr_ipc::client::LinkWriter,
        session_id: SessionId,
        module: std::sync::Weak<AttentionModule>,
    ) -> Self {
        Self {
            session_id,
            module,
            writer: tokio::sync::Mutex::new(writer),
            waiters: std::sync::Mutex::new(BTreeMap::new()),
            closed: std::sync::atomic::AtomicBool::new(false),
            last_statement: std::sync::Mutex::new(None),
        }
    }

    /// Writes one frame no answer follows, all within `within`.
    ///
    /// A frame given up part way through leaves the stream unusable, so the link is closed then.
    async fn send(&self, frame: &ControlFrame, within: Duration) -> bool {
        let writing = std::sync::atomic::AtomicBool::new(false);
        let sent = tokio::time::timeout(within, async {
            let mut writer = self.writer.lock().await;
            if self.closed.load(Ordering::SeqCst) {
                return false;
            }
            writing.store(true, Ordering::SeqCst);
            let written = writer.write(frame).await;
            writing.store(false, Ordering::SeqCst);
            if written.is_err() {
                self.close();
                return false;
            }
            true
        })
        .await;
        sent.unwrap_or_else(|_| {
            if writing.load(Ordering::SeqCst) {
                self.close();
            }
            false
        })
    }

    /// Applies a statement of the worker's privacy fence, and acknowledges it once it is applied.
    ///
    /// The acknowledgement is written from a task of its own, so the loop reading this link goes
    /// on handing answers over while the writer is busy with a request that may be waiting for one
    /// of them.
    async fn statement(self: &Arc<Self>, statement: &AttentionBarrier) {
        let Some(module) = self.module.upgrade() else {
            return;
        };
        let applied = module.apply_statement(self, statement).await;
        drop(module);
        if !applied {
            return;
        }
        let acknowledgement =
            ControlFrame::AttentionBarrierAcknowledged(AttentionBarrierAcknowledged {
                request_id: statement.request_id,
                sequence: statement.sequence,
            });
        let link = Arc::clone(self);
        tokio::spawn(async move {
            link.send(&acknowledgement, ACKNOWLEDGEMENT_WAIT).await;
        });
    }

    /// Records the privacy generation a page or a text answer was decided under.
    async fn record(&self, generation: Nullable<U64>) {
        if let Some(module) = self.module.upgrade() {
            module
                .record(self.session_id, generation.0.map(U64::get))
                .await;
        }
    }

    fn waiters(
        &self,
    ) -> std::sync::MutexGuard<'_, BTreeMap<u64, tokio::sync::oneshot::Sender<ControlFrame>>> {
        self.waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Sends one request and waits for its answer, all within `within`.
    ///
    /// The bound covers the wait for the writer and the write as well as the answer, so a worker
    /// that stops reading cannot hold a read or a link for longer. A request given up part way
    /// through its frame leaves the stream unusable, so the link is closed then.
    async fn ask(
        &self,
        frame: ControlFrame,
        request_id: RequestId,
        within: Duration,
    ) -> Option<ControlFrame> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        self.waiters().insert(request_id.get(), answer);
        // Looked at after the waiter is in place: a link that closes after this look clears the
        // waiter, so the wait ends at once rather than at its bound.
        if self.closed.load(Ordering::SeqCst) {
            self.waiters().remove(&request_id.get());
            return None;
        }
        let writing = std::sync::atomic::AtomicBool::new(false);
        let outcome = tokio::time::timeout(within, async {
            {
                let mut writer = self.writer.lock().await;
                // A link that closed while this waited for the writer sends nothing more.
                if self.closed.load(Ordering::SeqCst) {
                    return None;
                }
                writing.store(true, Ordering::SeqCst);
                let written = writer.write(&frame).await;
                writing.store(false, Ordering::SeqCst);
                if written.is_err() {
                    self.close();
                    return None;
                }
            }
            answered.await.ok()
        })
        .await;
        self.waiters().remove(&request_id.get());
        match outcome {
            Ok(answer) => answer,
            Err(_) => {
                if writing.load(Ordering::SeqCst) {
                    self.close();
                }
                None
            }
        }
    }

    /// Hands every answer to the request it answers, until the connection ends.
    ///
    /// Frames are handled in the order they arrive. A statement of the worker's privacy fence is
    /// applied before the next frame is read, and the generation an answer was decided under is
    /// recorded before the answer is handed on, so a new connection's first statement is in place
    /// before anything it carries is served.
    async fn read_loop(link: Arc<Self>, mut reader: kr_ipc::client::LinkReader) {
        loop {
            let Ok(frame) = reader.read().await else {
                break;
            };
            let request_id = match &frame {
                ControlFrame::AttentionBarrier(statement) => {
                    link.statement(statement).await;
                    continue;
                }
                ControlFrame::AttentionSourcePage(page) => {
                    link.record(page.privacy_generation).await;
                    page.request_id
                }
                ControlFrame::AttentionTextAnswer(answer) => {
                    link.record(answer.privacy_generation).await;
                    answer.request_id
                }
                ControlFrame::Response(response) => response.request_id,
                _ => continue,
            };
            if let Some(waiter) = link.waiters().remove(&request_id.get()) {
                let _ = waiter.send(frame);
            }
        }
        link.close();
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.waiters().clear();
    }
}

// ----- Translation -----------------------------------------------------------------------------

/// The changes a summary job is built from: the newest the request may carry.
fn newest_changes(source: &kr_attention::visit::SummarySource) -> &[kr_attention::visit::Change] {
    let skipped = source
        .changes
        .len()
        .saturating_sub(kr_describe::summary::MAX_SUMMARY_CHANGES);
    &source.changes[skipped..]
}

/// The moments of the earliest and of the latest of `changes`, none when there are none.
///
/// A log holds changes in the order they were recorded, which is not the order they happened in: a
/// session's question records are read before its host's own events, so a change recorded later
/// can be older. What a summary says of the changes is held to the earliest of them, whichever
/// place that one has in the log.
fn moments(changes: &[kr_attention::visit::Change]) -> Option<(u64, u64)> {
    let at = || changes.iter().map(|change| change.at_ms.get());
    Some((at().min()?, at().max()?))
}

/// Builds the request for a summary of the changes in `source`.
///
/// The interval is the whole of what was frozen: from the cursor the actor had acknowledged to the
/// cursor the log had reached, and its moments are the earliest and the latest of every change the
/// log retains in it, so a grant is held to the earliest of them even when the newest are all the
/// job reads. Each of the newest changes carries the host's own words, or the text read for it
/// from its session; a change whose text was not read carries none. `read` is indexed by the
/// change's place among the newest.
fn summary_ask(
    session_id: SessionId,
    source: &kr_attention::visit::SummarySource,
    read: &BTreeMap<usize, String>,
    generation: Option<kr_worker::privacy::PrivacyGeneration>,
) -> Option<kr_describe::summary::SummaryAsk> {
    use kr_describe::context::{CursorInterval, ProjectText};
    use kr_describe::summary::{SummaryAsk, SummaryChange};

    let (from_ms, to_ms) = moments(&source.changes)?;
    let changes: Vec<SummaryChange> = newest_changes(source)
        .iter()
        .enumerate()
        .map(|(index, change)| SummaryChange {
            cursor: change.cursor,
            kind: change.kind.as_str(),
            at_ms: change.at_ms.get(),
            text: match &change.text {
                Text::Host(words) => ProjectText::new(words),
                Text::Record(_) => read.get(&index).and_then(|text| ProjectText::new(text)),
            },
        })
        .collect();
    SummaryAsk::new(
        session_id,
        CursorInterval::new(source.from_cursor, source.head),
        from_ms,
        to_ms,
        generation,
        changes,
    )
}

/// Turns one page's records into the typed events the store reads, in each source's order.
#[must_use]
pub fn events_of(session_id: SessionId, page: &AttentionSourcePage) -> Vec<SourceEvent> {
    let mut events: Vec<SourceEvent> = page
        .questions
        .records
        .iter()
        .map(|record| question_event(session_id, record))
        .collect();
    events.extend(
        page.approvals
            .records
            .iter()
            .map(|record| approval_event(session_id, record)),
    );
    events.extend(
        page.host_events
            .records
            .iter()
            .map(|record| host_event(session_id, record)),
    );
    events
}

/// Turns one broker transition into the event the store reads.
///
/// The transition that interpreted an approval raises it, under the resource's identifier as its
/// request, and an approval that reaches a terminal state is resolved. Everything else the broker
/// records moves the cursor and nothing more: a request nothing has interpreted is a claim and
/// not an approval, a claim given back or an answer on its way leaves the approval as it is, and
/// raising it again would announce it again. The event carries no text: the store keeps none, and
/// what an approval asks is the application's to show.
#[must_use]
pub fn approval_event(session_id: SessionId, record: &AttentionApprovalRecord) -> SourceEvent {
    // A resource's identifier is a UUID, which an opaque identifier always takes; one it did not
    // take would be a record nothing can raise, and it moves the cursor all the same.
    let request_id = ApprovalRequestId::new(record.resource_id.to_string()).ok();
    let kind = match request_id {
        Some(request_id) if record.interpreted && record.state == PendingState::Pending => {
            EventKind::ApprovalRequested {
                request_id,
                session_id,
                summary: String::new(),
            }
        }
        Some(request_id) if record.approval && record.state.is_terminal() => {
            EventKind::ApprovalResolved {
                request_id,
                session_id,
            }
        }
        _ => EventKind::Observed,
    };
    SourceEvent::new(
        EventCursor::in_session(
            session_id,
            AttentionSource::Approvals,
            record.sequence.get(),
        ),
        record.recorded_at_ms,
        kind,
    )
}

/// Turns one question transition into the event the store reads.
///
/// The event carries no text: the store keeps none, and reads the record's text from its owner
/// when it serves it.
#[must_use]
pub fn question_event(session_id: SessionId, record: &AttentionQuestionRecord) -> SourceEvent {
    let kind = match record.kind {
        // An item is not a question a person answers: it is an entry that shows the phone where
        // to read it. The record carries no words, so the event names the item and nothing else.
        // A file item raises no entry here: its entry belongs to the devices that selected the
        // file capability and carries words of its own, which the door that serves offers adds.
        QuestionEventKind::Created
            if record.quiet_item
                && record.item_form == Some(kr_protocol::question::ItemForm::File) =>
        {
            EventKind::Observed
        }
        QuestionEventKind::Created if record.quiet_item => EventKind::ItemPending {
            question_id: record.question_id,
            session_id: record.session_id,
        },
        QuestionEventKind::Created => EventKind::QuestionPending {
            question_id: record.question_id,
            session_id: record.session_id,
            verified: record.verified,
            pending_since_ms: record.pending_since_ms,
            pending_since_anchor: None,
            summary: String::new(),
        },
        QuestionEventKind::Answered => EventKind::QuestionResolved {
            question_id: record.question_id,
            session_id: record.session_id,
            answered: true,
        },
        QuestionEventKind::Cancelled | QuestionEventKind::Expired => EventKind::QuestionResolved {
            question_id: record.question_id,
            session_id: record.session_id,
            answered: false,
        },
    };
    SourceEvent::new(
        EventCursor::in_session(
            session_id,
            AttentionSource::Questions,
            record.sequence.get(),
        ),
        record.recorded_at_ms,
        kind,
    )
}

/// Turns one host event into the event the store reads.
///
/// A notification is a rule's condition, and one is known to the store by its fingerprint rather
/// than by what it said. So is a turn that ended and a command that failed, which the worker
/// records itself: the record's sequence is the version of the turn's result and the identity of
/// the command, so a turn that ends again is later review work and two commands that read alike
/// are two failures. Anything else moves the cursor and nothing more.
#[must_use]
pub fn host_event(session_id: SessionId, record: &AttentionHostRecord) -> SourceEvent {
    // A worker's notice about a plugin binding it holds is the trusted adapter rule's. Only the
    // worker writes the member, so an application's notification, which never carries it, cannot
    // raise or resolve one; the transition travels whether or not the text does.
    let kind = if let Some(notice) = record.adapter.0.as_ref() {
        match notice.transition {
            kr_protocol::attention::AdapterTransition::Revoked => EventKind::AdapterFailed {
                plugin_id: notice.plugin_id.clone(),
                session_id: Some(session_id),
                detail: record
                    .text
                    .0
                    .clone()
                    .unwrap_or_else(|| "revoked by its repository".to_owned()),
            },
            kr_protocol::attention::AdapterTransition::Cleared => EventKind::AdapterRecovered {
                plugin_id: notice.plugin_id.clone(),
            },
        }
    } else if let Some(work) = record.session_event.as_ref() {
        match work {
            kr_protocol::attention::SessionEventNotice::TurnCompleted { turn_id } => {
                EventKind::TurnCompleted {
                    session_id,
                    turn_id: turn_id.clone(),
                    version: record.sequence.get(),
                    change_set: None,
                    summary: String::new(),
                }
            }
            kr_protocol::attention::SessionEventNotice::CommandCompleted { exit_status } => {
                EventKind::CommandCompleted {
                    session_id,
                    command: record.sequence.get().to_string(),
                    exit_code: i32::try_from(exit_status.get()).unwrap_or(i32::MAX),
                }
            }
            // A wait that begins raises the waiting agent's item, and every other change of the
            // record ends it. A turn that ended is review work, once: the row's sequence is the
            // turn's identity, so a record rebuilt from the journal raises the same item. A turn
            // that was cut short (idle) and the end of a record raise nothing, and end the wait.
            // A change that shows the agent went on (a turn begins or is cut short, a wait begins, a
            // person's input arrives, another turn ends) also ends the finished turn that an
            // earlier change raised; the end of the record does not. The product is the name the
            // host's table gives the program, or empty: it is all of the program that reaches the
            // item's words.
            kr_protocol::attention::SessionEventNotice::AgentSignal(signal) => {
                use kr_protocol::signal::AgentSignalChange;
                let pid = signal.process.pid.get();
                let start_value = signal.process.start_value.get();
                let source: String = signal
                    .source
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
                let product = signal
                    .product
                    .0
                    .map_or_else(String::new, |product| product.product_name().to_owned());
                match signal.change {
                    AgentSignalChange::Waiting => EventKind::AgentWaiting {
                        session_id,
                        pid,
                        start_value,
                        source,
                        product,
                    },
                    AgentSignalChange::Done => {
                        match kr_protocol::ids::AgentTurnId::new(format!(
                            "signal-{}",
                            record.sequence.get()
                        )) {
                            Ok(turn_id) => EventKind::AgentDone {
                                session_id,
                                turn_id,
                                version: record.sequence.get(),
                                at_terminal: signal.terminal && signal.typed,
                                product,
                            },
                            Err(_) => EventKind::Observed,
                        }
                    }
                    AgentSignalChange::Attended => EventKind::AgentAttended {
                        session_id,
                        pid,
                        start_value,
                        source,
                    },
                    AgentSignalChange::Working
                    | AgentSignalChange::Idle
                    | AgentSignalChange::Ended => EventKind::AgentSettled {
                        session_id,
                        pid,
                        start_value,
                        source,
                        // A turn that begins shows the agent went on, and so does a turn cut
                        // short: the worker records it only after a turn it counted began. The
                        // record's end does not: an agent that exits at once after its turn
                        // keeps the notice of that turn.
                        went_on: signal.change != AgentSignalChange::Ended,
                    },
                }
            }
        }
    } else if record.notification {
        EventKind::ApplicationNotice {
            session_id,
            notice: kr_attention::event::ApplicationNotice {
                id: None,
                title: None,
                body: String::new(),
                lease_held: false,
                fingerprint: record.fingerprint.0.map(|fingerprint| {
                    kr_attention::event::Fingerprint::from_bytes(*fingerprint.as_bytes())
                }),
            },
        }
    } else {
        EventKind::Observed
    };
    SourceEvent::new(
        EventCursor::in_session(
            session_id,
            AttentionSource::HostEvents,
            record.sequence.get(),
        ),
        record.recorded_at_ms,
        kind,
    )
}

/// Turns one record of the workflow journal's stream into the event the store reads.
///
/// A record that raises an item carries the grant the paused revision or chain acts under, read
/// from the journal now: the grant the revision names, or the one the chain's root run acts under,
/// both facts that never change. An item whose grant the journal cannot name is left to the owner
/// at this machine alone.
fn automation_event(
    journal: &WorkflowStore,
    event: &JournalEvent,
) -> kr_automation::Result<SourceEvent> {
    let cursor = EventCursor::new(AttentionSource::Automation, event.sequence);
    let at = TimestampMs::new(event.recorded_at_ms);
    // The journal hands this reader only its own types, so every record is one; anything else
    // would move the cursor and raise nothing.
    let Some(record) = AttentionOutboxRecord::of(event) else {
        return Ok(SourceEvent::new(cursor, at, EventKind::Observed));
    };
    let subject = match record.subject {
        AttentionSubject::Workflow {
            workflow_id,
            revision,
        } => AttentionAutomationSubject::Workflow {
            workflow_id,
            revision: U64::new(revision),
        },
        AttentionSubject::CausalRoot(causal_root_id) => {
            AttentionAutomationSubject::CausalChain { causal_root_id }
        }
    };
    let kind = if record.ends_condition {
        EventKind::AutomationResumed { subject }
    } else {
        let grant_id = match record.subject {
            AttentionSubject::Workflow {
                workflow_id,
                revision,
            } => journal
                .get_definition(workflow_id, revision)?
                .map(|installed| installed.definition.grant_reference),
            AttentionSubject::CausalRoot(causal_root_id) => journal.chain_grant(causal_root_id)?,
        };
        EventKind::AutomationPaused {
            subject,
            reason: record.reason,
            grant_id,
        }
    };
    Ok(SourceEvent::new(cursor, at, kind))
}

/// The refusal a workflow journal that could not be read or written is reported with.
fn journal_error(error: kr_automation::AutomationError) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::StorageUnavailable,
        format!("the workflow journal: {error}"),
    )
}

/// Where the store has read one session's three sources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cursors {
    questions: u64,
    approvals: u64,
    host_events: u64,
}

impl Cursors {
    /// Whether a page read from these cursors reached the head of every source.
    fn reached_by(self, page: &AttentionSourcePage) -> bool {
        complete(
            self.questions,
            page.questions.head.get(),
            page.questions
                .records
                .last()
                .map(|record| record.sequence.get()),
        ) && complete(
            self.approvals,
            page.approvals.head.get(),
            page.approvals
                .records
                .last()
                .map(|record| record.sequence.get()),
        ) && complete(
            self.host_events,
            page.host_events.head.get(),
            page.host_events
                .records
                .last()
                .map(|record| record.sequence.get()),
        )
    }
}

/// Whether one source's part of a page reached the source's head.
const fn complete(cursor: u64, head: u64, last: Option<u64>) -> bool {
    match last {
        Some(last) => last >= head,
        None => cursor >= head,
    }
}

// ----- Helpers ---------------------------------------------------------------------------------

/// Reduces a boot identity to what the store compares one boot's readings by.
fn boot_mark(identity: &kr_protocol::identity::BootIdentity) -> kr_attention::time::BootMark {
    let mut bytes = format!("{:?}", identity.source).into_bytes();
    bytes.push(b'|');
    bytes.extend_from_slice(identity.value.as_slice());
    kr_attention::time::BootMark::of(&bytes)
}

/// Returns the host's clocks now with the wall clock unproven: what the store reads before the
/// daemon has attached the host's decision about it, and when that decision cannot be read.
fn unproven_reading(boot: kr_attention::time::BootMark) -> HostReading {
    HostReading::new(
        boot,
        kr_ipc::clock::boot_elapsed_ms(),
        kr_ipc::now_ms().get(),
        false,
    )
}

/// Returns what the kernel says about the process a claim names.
fn liveness(held: &kr_protocol::identity::ProcessStartIdentity) -> Liveness {
    match kr_ipc::identity::process_state(held) {
        kr_ipc::identity::ProcessState::Running => Liveness::Running,
        kr_ipc::identity::ProcessState::Ended => Liveness::Ended,
        kr_ipc::identity::ProcessState::Unknown { .. } => Liveness::Unknown,
    }
}

fn next_request() -> RequestId {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    RequestId::new(NEXT.fetch_add(1, Ordering::Relaxed))
}

fn action_key(actor: &ActorId, mutation: &MutationRequest, method: Method) -> Answer<ActionKey> {
    let digest = kr_protocol::digest::mutation_digest(mutation, actor)
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))?;
    Ok(ActionKey {
        actor: actor.clone(),
        action_id: mutation.action_id.get().to_string(),
        method: method.as_str().to_owned(),
        digest: digest.as_bytes().to_vec(),
    })
}

/// Why a mutation was not performed: refused before the store was asked, or by the store.
enum Unperformed {
    Refused(ControllerError),
    Store(kr_attention::Error),
}

/// Returns the result a performed mutation answers with, first time and on every repeat.
///
/// A quiet-hours window's result is decided from the window the store committed and the reading
/// it committed under, so a repeat answers exactly what the first answer said.
fn result_of(answer: &Answered, reading: HostReading) -> Answer<ParamsValue> {
    match answer {
        Answered::Acknowledged(result) => encode(result),
        Answered::QuietHours(quiet) => encode(&quiet_result(quiet.clone(), reading)),
        Answered::Reviewed(result) => encode(result),
        Answered::Visited(result) => encode(result),
    }
}

/// The answer a quiet-hours window gives under one reading.
fn quiet_result(
    quiet: Option<kr_protocol::attention::QuietHours>,
    reading: HostReading,
) -> AttentionQuietHoursResult {
    let quiet_now = reading.wall_proven
        && quiet
            .as_ref()
            .is_some_and(|window| window.covers(reading.minute_of_day()));
    AttentionQuietHoursResult {
        quiet_hours: Nullable(quiet),
        quiet_now,
        quiet_hours_provable: reading.wall_proven,
    }
}

/// Returns what the record of a performed mutation keeps: the result it answered with.
fn encode_answer(answer: &Answered, reading: HostReading) -> Vec<u8> {
    result_of(answer, reading)
        .ok()
        .map(|value| kr_cbor::encode(value.as_value()))
        .unwrap_or_default()
}

/// Reads the answer an action's record keeps. The action was performed, and an answer that cannot
/// be read leaves open what it came to, which a transient word would have the caller send again.
fn decode_answer(bytes: &[u8]) -> Answer<ParamsValue> {
    kr_cbor::decode(bytes, &kr_cbor::Limits::DEFAULT)
        .map(ParamsValue::new)
        .map_err(|_| ControllerError::record_unreadable("attention actions").to_protocol_error())
}

fn frame(request_id: RequestId, answer: Answer<ParamsValue>) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: match answer {
            Ok(value) => Outcome::Ok(value),
            Err(error) => Outcome::Error(error),
        },
    })
}

fn typed<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Answer<T> {
    params
        .to_typed()
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
}

fn parse<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Result<T> {
    params
        .to_typed()
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Answer<ParamsValue> {
    ParamsValue::from_typed(value)
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
}

/// Returns the log's own cursor for the number a caller sent back, or the refusal when this host
/// did not give the caller that number.
fn cursor_of(
    store: &Attention,
    caller: &Caller,
    actor: &ActorId,
    session_id: SessionId,
    shown: u64,
) -> Answer<u64> {
    let numbering = caller
        .view(|viewer| store.numbering(actor, viewer, session_id))
        .map_err(refusal)?;
    match numbering {
        None => Ok(shown),
        Some(numbering) => numbering
            .cursor(shown)
            .ok_or_else(|| ProtocolError::new(ErrorCode::InvalidArgument, CURSOR_NOT_TAKEN)),
    }
}

/// What a caller is told when it sends back a cursor this host does not take from it now: one it
/// was never given, or one its view has since moved past (retention, or a change it cannot read
/// recorded while its view was empty).
const CURSOR_NOT_TAKEN: &str = "that cursor is not one this host takes from this device now; read the view again and send a cursor from it";

fn storable(value: u64, what: &str) -> Answer<()> {
    if value > MAX_STORED_COUNTER {
        return Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("{what} is at most {MAX_STORED_COUNTER}"),
        ));
    }
    Ok(())
}

fn unknown_subject(subject: &ReviewSubject) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::InvalidArgument,
        format!(
            "this host holds no review subject {}",
            kr_attention::review::subject_key(subject)
        ),
    )
}

fn check_quiet_hours(params: &AttentionQuietHoursParams) -> Answer<()> {
    let Some(quiet) = params.quiet_hours.as_ref() else {
        return Ok(());
    };
    let day = kr_protocol::attention::MINUTES_IN_DAY;
    if quiet.start_minute.get() >= day || quiet.end_minute.get() >= day {
        return Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("a quiet-hours bound is a minute of the UTC day, below {day}"),
        ));
    }
    if quiet
        .zone
        .as_ref()
        .is_some_and(|zone| zone.len() > MAX_ZONE_LEN)
    {
        return Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("a time-zone name is at most {MAX_ZONE_LEN} bytes"),
        ));
    }
    Ok(())
}

fn check_visit(params: &VisitAcknowledgeParams) -> Answer<()> {
    storable(params.acknowledged_cursor.get(), "an acknowledged cursor")?;
    if params.views.len() > usize::try_from(MAX_RETAINED_LOG_VIEWS).unwrap_or(usize::MAX) {
        return Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("an actor retains at most {MAX_RETAINED_LOG_VIEWS} log views"),
        ));
    }
    for view in &params.views {
        if view.view_id.is_empty() || view.view_id.len() > MAX_LOG_VIEW_ID_LEN {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!("a log view identifier is 1 to {MAX_LOG_VIEW_ID_LEN} bytes"),
            ));
        }
        if view.filter.len() > MAX_LOG_VIEW_FILTER_LEN {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!("a log view filter is at most {MAX_LOG_VIEW_FILTER_LEN} bytes"),
            ));
        }
        storable(view.source_offset.get(), "a log view offset")?;
    }
    Ok(())
}

/// Translates the store's refusal into the code a caller is given.
fn refusal(error: kr_attention::Error) -> ProtocolError {
    use kr_attention::Error;
    match error {
        Error::UnknownReviewSubject { subject } => ProtocolError::new(
            ErrorCode::InvalidArgument,
            format!("this host holds no review subject {subject}"),
        ),
        Error::UnknownReviewVersion {
            subject,
            version,
            current,
        } => ProtocolError::new(
            ErrorCode::DraftConflict,
            format!("{subject} is at version {current}, not {version}"),
        ),
        Error::UnknownContinuation { key } => ProtocolError::new(
            ErrorCode::DraftConflict,
            format!("this caller's view holds no {key}, so a page cannot continue after it"),
        ),
        Error::TooManyActors { bound } => ProtocolError::new(
            ErrorCode::QuotaExceeded,
            format!("the attention store holds {bound} actors, which is its bound"),
        ),
        Error::RevisionAhead {
            key,
            revision,
            current,
        } => ProtocolError::new(
            ErrorCode::DraftConflict,
            format!("{key} is at revision {current}, not {revision}"),
        ),
        Error::ActionConflict { action } => ProtocolError::new(
            ErrorCode::IdConflict,
            format!("action {action} was already used for a different request"),
        ),
        other => ProtocolError::new(ErrorCode::StorageUnavailable, other.to_string()),
    }
}

fn store_error(error: kr_attention::Error) -> ControllerError {
    ControllerError::refused(&refusal(error))
}

fn refusal_to_error(error: ProtocolError) -> ControllerError {
    ControllerError::refused(&error)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Instant;

    use kr_ipc::clock::SharedClock as _;
    use kr_ipc::framed::{FrameReader, FrameWriter};
    use kr_protocol::attention::{
        AttentionApprovalSlice, AttentionHostSlice, AttentionQuestionSlice, AttentionReadResult,
        AttentionRecordText, AttentionTextAnswer, VisitChangedResult,
    };
    use kr_protocol::frame::StreamKind;
    use kr_protocol::ids::{PendingResourceId, QuestionId};
    use kr_protocol::method::MethodVersion;
    use kr_protocol::scalars::TimestampMs;
    use kr_protocol::session::DisplayNumber;

    use super::*;
    use futures_util::FutureExt as _;

    /// A worker's adapter notice is the trusted adapter rule's, keyed on the package and carrying
    /// the session: `revoked` raises it with the text or, withheld, a line of this build's own,
    /// and `cleared` resolves it. An application's notification saying the same thing is an
    /// application notice and nothing else.
    #[test]
    fn an_adapter_notice_is_the_adapter_rule_and_a_notification_is_not() {
        let session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]));
        let plugin = kr_protocol::ids::PluginId::new("kalareach/claude-code").expect("an id");
        let record =
            |text: Option<&str>,
             notification: bool,
             transition: Option<kr_protocol::attention::AdapterTransition>| {
                AttentionHostRecord {
                    sequence: U64::new(1),
                    notification,
                    recorded_at_ms: TimestampMs::new(0),
                    text: Nullable::from(text.map(str::to_owned)),
                    fingerprint: Nullable::null(),
                    adapter: Nullable::from(transition.map(|transition| {
                        kr_protocol::attention::AdapterNotice {
                            plugin_id: plugin.clone(),
                            transition,
                        }
                    })),
                    session_event: None,
                }
            };
        let warning = "kalareach/claude-code 1.0.0 was revoked by its repository";
        let revoked = kr_protocol::attention::AdapterTransition::Revoked;
        let cleared = kr_protocol::attention::AdapterTransition::Cleared;
        assert_eq!(
            host_event(session, &record(Some(warning), false, Some(revoked))).kind,
            EventKind::AdapterFailed {
                plugin_id: plugin.clone(),
                session_id: Some(session),
                detail: warning.to_owned(),
            }
        );
        assert_eq!(
            host_event(session, &record(None, false, Some(revoked))).kind,
            EventKind::AdapterFailed {
                plugin_id: plugin.clone(),
                session_id: Some(session),
                detail: "revoked by its repository".to_owned(),
            }
        );
        assert_eq!(
            host_event(session, &record(None, false, Some(cleared))).kind,
            EventKind::AdapterRecovered {
                plugin_id: plugin.clone(),
            }
        );
        assert!(matches!(
            host_event(session, &record(Some(warning), true, None)).kind,
            EventKind::ApplicationNotice { .. }
        ));
    }

    /// KR-REQ-18.02: the request for a summary is for the whole interval that was frozen and reads
    /// the newest changes only. Its earliest and latest moments are those of every change the
    /// log retains in it, so a grant is held to the oldest even when the newest are all the job
    /// reads; each change carries the host's own words or the text read for it, and one whose
    /// text was not read carries none.
    #[test]
    fn a_summary_request_is_for_the_whole_interval_and_reads_the_newest_changes() {
        use kr_attention::visit::{Change, SummarySource};
        use kr_protocol::attention::SemanticChangeKind;

        let session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]));
        let changes: Vec<Change> = (3..80_u64)
            .map(|cursor| Change {
                cursor,
                kind: SemanticChangeKind::CommandCompleted,
                session_id: session,
                text: if cursor % 2 == 0 {
                    Text::Host(format!("words {cursor}"))
                } else {
                    Text::Record(EventCursor::in_session(
                        session,
                        AttentionSource::HostEvents,
                        cursor,
                    ))
                },
                at_ms: TimestampMs::new(1_000 + cursor),
            })
            .collect();
        let source = SummarySource {
            from_cursor: 3,
            head: 80,
            changes,
        };
        let newest = newest_changes(&source);
        assert_eq!(newest.len(), kr_describe::summary::MAX_SUMMARY_CHANGES);
        assert_eq!(newest.last().map(|change| change.cursor), Some(79));
        // The text was read for the third newest record and for no other.
        let record_index = newest
            .iter()
            .position(|change| change.cursor == 77)
            .expect("a record among the newest");
        let read = BTreeMap::from([(record_index, "read from the worker".to_owned())]);
        let generation = Some(kr_worker::privacy::PrivacyGeneration::new(4));
        let ask = summary_ask(session, &source, &read, generation).expect("a request");

        assert_eq!(
            (ask.interval.from, ask.interval.to),
            (3, 80),
            "the whole of what was frozen"
        );
        assert_eq!(
            (ask.from_ms, ask.to_ms),
            (1_003, 1_079),
            "the earliest and latest moments of the retained changes, though the job reads the newest"
        );
        assert_eq!(ask.generation, generation);
        assert_eq!(ask.changes.len(), kr_describe::summary::MAX_SUMMARY_CHANGES);
        assert_eq!(
            ask.earlier,
            77 - kr_describe::summary::MAX_SUMMARY_CHANGES as u64,
            "the changes of the interval the request does not carry"
        );
        let text_of = |cursor: u64| {
            ask.changes
                .iter()
                .find(|change| change.cursor == cursor)
                .and_then(|change| change.text.as_ref().map(|text| text.as_str().to_owned()))
        };
        assert_eq!(
            text_of(78).as_deref(),
            Some("words 78"),
            "the host's own words"
        );
        assert_eq!(
            text_of(77).as_deref(),
            Some("read from the worker"),
            "the text read for the change"
        );
        assert_eq!(
            text_of(79),
            None,
            "a text that was not read is not guessed at"
        );
        assert_eq!(
            ask.changes
                .iter()
                .find(|change| change.cursor == 78)
                .map(|change| change.kind),
            Some("command_completed")
        );
        let empty = SummarySource {
            from_cursor: 3,
            head: 3,
            changes: Vec::new(),
        };
        assert!(summary_ask(session, &empty, &BTreeMap::new(), None).is_none());
    }

    /// KR-REQ-18.02: the order of a log is the order its changes were recorded in, and a session's
    /// question records are read before its host's own events, so it is not the order they
    /// happened in. The moments a request carries are the earliest and the latest of every change
    /// the log retains in the interval, whichever place they have in it.
    #[test]
    fn a_summary_request_carries_the_earliest_and_latest_moments_whatever_their_order_in_the_log() {
        use kr_attention::visit::{Change, SummarySource};
        use kr_protocol::attention::SemanticChangeKind;

        let session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]));
        let change = |cursor: u64, at_ms: u64| Change {
            cursor,
            kind: SemanticChangeKind::AdapterState,
            session_id: session,
            text: Text::Host(format!("words {cursor}")),
            at_ms: TimestampMs::new(at_ms),
        };
        let source = SummarySource {
            from_cursor: 10,
            head: 13,
            changes: vec![change(10, 2_000), change(11, 1_000), change(12, 1_500)],
        };
        let ask = summary_ask(session, &source, &BTreeMap::new(), None).expect("a request");
        assert_eq!((ask.from_ms, ask.to_ms), (1_000, 2_000));
    }

    /// KR-REQ-18.02 and KR-REQ-24.11: what text was read for a summary is bound to the generation
    /// the worker decided it under, and a worker that did not say which, or answered under two,
    /// leaves nothing to bind it to: the request is not made.
    #[test]
    fn the_generation_text_was_read_under_is_one_the_worker_named() {
        let session = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]));
        let elsewhere = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([8; 16]));
        let entry = |session_id: SessionId, generation: Option<u64>| TicketEntry {
            session_id,
            generation,
            release_until: 0,
        };
        let ticket = |entries: Vec<TicketEntry>| Ticket {
            entries,
            generated: Vec::new(),
        };
        let named = |generation: u64| Some(kr_worker::privacy::PrivacyGeneration::new(generation));
        assert_eq!(ticket(Vec::new()).generation_of(session), Ok(None));
        assert_eq!(
            ticket(vec![entry(session, Some(4))]).generation_of(session),
            Ok(named(4))
        );
        assert_eq!(
            ticket(vec![entry(session, Some(4)), entry(session, Some(4))]).generation_of(session),
            Ok(named(4)),
            "two batches under one generation"
        );
        assert_eq!(
            ticket(vec![entry(session, Some(4)), entry(session, Some(5))]).generation_of(session),
            Err(())
        );
        assert_eq!(
            ticket(vec![entry(session, None)]).generation_of(session),
            Err(()),
            "an answer that does not say"
        );
        assert_eq!(
            ticket(vec![entry(elsewhere, None)]).generation_of(session),
            Ok(None),
            "another session's answers are its own"
        );
    }

    /// A reach that connects to nothing and answers a closure as the test says.
    struct Stub {
        unaccounted: bool,
    }

    impl Reach for Stub {
        fn connect<'a>(
            &'a self,
            _worker: &'a KnownWorker,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>
        {
            Box::pin(async { Err(ControllerError::supervision("this test connects nothing")) })
        }

        fn unaccounted<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            let unaccounted = self.unaccounted;
            Box::pin(async move { unaccounted })
        }

        fn cleanup_owed<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn closed_journal(&self, _session_id: SessionId) -> ClosedJournal {
            ClosedJournal::Unreadable
        }

        fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
            None
        }
    }

    /// A reach whose closed journal is held back for now, and which counts the looks at it.
    #[derive(Default)]
    struct HeldBack {
        looks: std::sync::atomic::AtomicUsize,
    }

    impl HeldBack {
        fn looks(&self) -> usize {
            self.looks.load(Ordering::SeqCst)
        }
    }

    impl Reach for HeldBack {
        fn connect<'a>(
            &'a self,
            _worker: &'a KnownWorker,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>
        {
            Box::pin(async { Err(ControllerError::supervision("this test connects nothing")) })
        }

        fn unaccounted<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn cleanup_owed<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn closed_journal(&self, _session_id: SessionId) -> ClosedJournal {
            self.looks.fetch_add(1, Ordering::SeqCst);
            ClosedJournal::HeldBack
        }

        fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
            None
        }
    }

    /// A closed session whose journal is held back for now, because a worker may still own it or
    /// the daemon was busy, is tried again later. It is not finished with gaps that have no end,
    /// which is what a journal that cannot be read is, and which nothing tries again.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_journal_held_back_for_now_is_tried_again_and_not_finished_with_gaps() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let held = SessionId::new(kr_ipc::new_uuid());
        let unreadable = SessionId::new(kr_ipc::new_uuid());

        module.session_closed(&HeldBack::default(), held).await;
        module
            .session_closed(&Stub { unaccounted: false }, unreadable)
            .await;

        assert!(
            !module.finalised(held),
            "a held back journal is not finished"
        );
        assert!(
            module.origins().unfinished.contains(&held),
            "and is on the list to be tried again"
        );
        assert!(
            module.finalised(unreadable),
            "control: a journal that cannot be read is finished with gaps"
        );
    }

    /// A journal that stays held back is looked at less often each time, up to five minutes
    /// apart, on the continuous clock the case gives; the session's items stay held while it waits.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_journal_held_back_for_good_is_looked_at_less_often_each_time() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let reach = HeldBack::default();
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let seconds = |seconds: u64| seconds * 1_000;

        module
            .session_closed_at(&reach, session_id, seconds(100))
            .await;
        assert_eq!(reach.looks(), 1, "the closure looks once");
        module.finish_again_at(&reach, seconds(104)).await;
        assert_eq!(reach.looks(), 1, "and not again before five seconds");
        module.finish_again_at(&reach, seconds(105)).await;
        assert_eq!(reach.looks(), 2);
        module.finish_again_at(&reach, seconds(114)).await;
        assert_eq!(reach.looks(), 2, "the second wait is ten seconds");
        module.finish_again_at(&reach, seconds(115)).await;
        assert_eq!(reach.looks(), 3);
        assert_eq!(
            module.closure_retry_wait(seconds(115)),
            Duration::from_secs(20),
            "the third wait is twenty seconds, and the loop sleeps no less"
        );
        assert!(
            module.origins().closing.contains(&session_id),
            "the session stays closing, and its items stay held, while the journal is held back"
        );

        let mut now = seconds(115);
        for _ in 0..12 {
            now += module.closure_retry_wait(now).as_millis() as u64;
            module.finish_again_at(&reach, now).await;
        }
        assert_eq!(
            module.closure_retry_wait(now),
            CLOSURE_RETRY_MAX,
            "the wait stops growing at five minutes"
        );
    }

    /// A session whose journal was held back is read to its end by the first try that is due once
    /// the hold has lifted. It is then finished, and neither its wait nor its place on the list of
    /// sessions to try again is kept.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_whose_hold_lifts_is_finished_and_keeps_no_wait() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let held = HeldBack::default();
        let readable = Readable {
            path: temp.environment().state_dir().join("closed.sqlite3"),
            owed: false,
        };
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let seconds = |seconds: u64| seconds * 1_000;

        module
            .session_closed_at(&held, session_id, seconds(100))
            .await;
        module.finish_again_at(&held, seconds(105)).await;
        assert!(
            module.origins().held_back.contains_key(&session_id),
            "two tries found it held back, so the next is due ten seconds on"
        );

        module.finish_again_at(&readable, seconds(114)).await;
        assert!(!module.finalised(session_id), "and is not made before then");
        module.finish_again_at(&readable, seconds(115)).await;
        assert!(module.finalised(session_id), "the try that is due reads it");
        {
            let origins = module.origins();
            assert!(origins.held_back.is_empty(), "and keeps no wait");
            assert!(
                origins.unfinished.is_empty()
                    && !origins.closing.contains(&session_id)
                    && !origins.ended.contains(&session_id),
                "or any hold on the session's items"
            );
        }
        assert_eq!(
            module.closure_retry_wait(seconds(115)),
            MAINTENANCE,
            "so the loop has nothing of it to wake for"
        );
    }

    /// A text read that opens the journal of a closing session whose journal was held back ends
    /// the session's wait and wakes the loop that tries it again, so the next pass finishes the
    /// session and its items are no longer held for the rest of a wait that outlasted the hold.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_text_read_that_opens_a_held_journal_ends_the_sessions_wait() {
        let world = Summarised::start();
        world.record_commands(&[1_000, 1_010], true);
        let held = HeldBack::default();
        let readable = Readable {
            path: world.temp.environment().state_dir().join("closed.sqlite3"),
            owed: false,
        };
        let seconds = |seconds: u64| seconds * 1_000;

        world
            .module
            .session_closed_at(&held, world.session_id, seconds(100))
            .await;
        world.module.finish_again_at(&held, seconds(105)).await;
        assert!(
            world
                .module
                .origins()
                .held_back
                .contains_key(&world.session_id),
            "two tries found it held back, so the next is due ten seconds on"
        );
        // Whatever woke the loop before is not the wake the read gives.
        let _ = tokio::time::timeout(Duration::ZERO, world.module.wake.notified()).await;

        world
            .changed_through(&readable, &owner(), &Caller::Owner)
            .await;
        assert!(
            world.module.origins().held_back.is_empty(),
            "the read found the journal open, so the session waits no longer"
        );
        assert!(
            tokio::time::timeout(Duration::ZERO, world.module.wake.notified())
                .await
                .is_ok(),
            "and the loop that tries it again was woken"
        );

        world.module.finish_again_at(&readable, seconds(106)).await;
        assert!(
            world.module.finalised(world.session_id),
            "so the next pass finishes it, before the wait it had would have ended"
        );
    }

    /// A reach whose closed journal is held back for the try that is looking at it, and which a
    /// text read opens in that moment.
    struct OpenedByAReadMeanwhile {
        module: Arc<AttentionModule>,
    }

    impl Reach for OpenedByAReadMeanwhile {
        fn connect<'a>(
            &'a self,
            _worker: &'a KnownWorker,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>
        {
            Box::pin(async { Err(ControllerError::supervision("this test connects nothing")) })
        }

        fn unaccounted<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn cleanup_owed<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn closed_journal(&self, session_id: SessionId) -> ClosedJournal {
            self.module.lift_the_wait(session_id);
            ClosedJournal::HeldBack
        }

        fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
            None
        }
    }

    /// A try that has found a journal held back does not put a wait back when a read opened the
    /// journal while it was looking: the hold it found is over.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_try_does_not_put_back_a_wait_a_read_has_ended() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let reach = OpenedByAReadMeanwhile {
            module: Arc::clone(&module),
        };
        let readable = Readable {
            path: temp.environment().state_dir().join("closed.sqlite3"),
            owed: false,
        };
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let seconds = |seconds: u64| seconds * 1_000;

        module
            .session_closed_at(&reach, session_id, seconds(100))
            .await;
        assert!(
            module.origins().held_back.is_empty(),
            "the try found the journal held back and a read opened it meanwhile: no wait"
        );
        assert!(
            module.origins().unfinished.contains(&session_id),
            "the session is still to be finished"
        );

        module.finish_again_at(&readable, seconds(100)).await;
        assert!(
            module.finalised(session_id),
            "and it is due at once, not after a wait"
        );
    }

    /// How a scripted reach answers one look at a closed session's journal.
    #[derive(Clone, Copy)]
    enum Look {
        /// A worker may still own it.
        Held,
        /// Its migration was made and failed.
        Fails,
        /// It can be read, from the journal the reach was given.
        Reads,
    }

    /// A reach whose closed journal answers each look as the script says, and then as its last
    /// answer said, and which counts the looks.
    struct Scripted {
        script: std::sync::Mutex<std::collections::VecDeque<Look>>,
        last: std::sync::Mutex<Look>,
        looks: std::sync::atomic::AtomicUsize,
        journal: Option<std::path::PathBuf>,
    }

    impl Scripted {
        fn new(script: impl IntoIterator<Item = Look>) -> Self {
            let script: std::collections::VecDeque<Look> = script.into_iter().collect();
            let last = script.back().copied().unwrap_or(Look::Held);
            Self {
                script: std::sync::Mutex::new(script),
                last: std::sync::Mutex::new(last),
                looks: std::sync::atomic::AtomicUsize::new(0),
                journal: None,
            }
        }

        /// The journal a look that finds it readable opens.
        fn reading(mut self, journal: std::path::PathBuf) -> Self {
            self.journal = Some(journal);
            self
        }

        fn looks(&self) -> usize {
            self.looks.load(Ordering::SeqCst)
        }
    }

    impl Reach for Scripted {
        fn connect<'a>(
            &'a self,
            _worker: &'a KnownWorker,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>
        {
            Box::pin(async { Err(ControllerError::supervision("this test connects nothing")) })
        }

        fn unaccounted<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn cleanup_owed<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn closed_journal(&self, _session_id: SessionId) -> ClosedJournal {
            self.looks.fetch_add(1, Ordering::SeqCst);
            let next = self
                .script
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop_front();
            let look = next.unwrap_or_else(|| {
                *self
                    .last
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });
            match look {
                Look::Held => ClosedJournal::HeldBack,
                Look::Fails => ClosedJournal::Failing,
                Look::Reads => ClosedJournal::Open(Box::new(
                    kr_worker::journal::Journal::open(
                        self.journal.as_ref().expect("a journal to read"),
                    )
                    .expect("the journal opens"),
                )),
            }
        }

        fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
            None
        }
    }

    /// Looks at `session_id` through `reach` each time it is due, on the clock `now` the case
    /// keeps, until it is finished or `looks` have been made through `reach` in all.
    async fn tried_until(
        module: &AttentionModule,
        reach: &Scripted,
        session_id: SessionId,
        now: &mut u64,
        looks: usize,
    ) {
        while reach.looks() < looks && !module.finalised(session_id) {
            *now += u64::try_from(module.closure_retry_wait(*now).as_millis()).unwrap_or(u64::MAX);
            module.finish_again_at(reach, *now).await;
        }
    }

    /// A journal whose migration keeps failing is tried again, the session staying closing and its
    /// items held, and after the tries the store makes it is finished with gaps, as a journal that
    /// cannot be read is. A try that finds it held back for another reason is not one of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_journal_whose_migration_keeps_failing_is_tried_a_bounded_number_of_times() {
        let tries = usize::try_from(FAILED_MIGRATION_TRIES).expect("a small count");
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let reach = Scripted::new([Look::Fails]);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let mut now = 100_000_u64;

        module.session_closed_at(&reach, session_id, now).await;
        tried_until(&module, &reach, session_id, &mut now, tries - 1).await;
        assert_eq!(reach.looks(), tries - 1);
        assert!(
            !module.finalised(session_id) && module.origins().closing.contains(&session_id),
            "a journal that failed to migrate is tried again, not finished with gaps"
        );
        tried_until(&module, &reach, session_id, &mut now, tries).await;
        assert_eq!(reach.looks(), tries, "the last try the store makes");
        assert!(
            module.finalised(session_id) && !module.origins().closing.contains(&session_id),
            "and a migration that failed every time is taken for a journal that cannot be read"
        );

        // Held back for a worker, again and again, and then failing: only the failures count.
        let held_then_failing = Scripted::new(
            std::iter::repeat_n(Look::Held, 3 * tries)
                .chain(std::iter::repeat_n(Look::Fails, tries)),
        );
        let other = SessionId::new(kr_ipc::new_uuid());
        module
            .session_closed_at(&held_then_failing, other, now)
            .await;
        tried_until(&module, &held_then_failing, other, &mut now, 4 * tries - 1).await;
        assert_eq!(held_then_failing.looks(), 4 * tries - 1);
        assert!(
            !module.finalised(other),
            "holds for a worker do not use up the tries a failing migration has"
        );
        tried_until(&module, &held_then_failing, other, &mut now, 4 * tries).await;
        assert!(module.finalised(other), "and the tenth failure ends it");
    }

    /// How many gaps with no known end the store holds for a session.
    fn gaps_of(module: &AttentionModule, session_id: SessionId) -> usize {
        module
            .store()
            .expect("the store")
            .engine()
            .expect("the engine")
            .gaps()
            .iter()
            .filter(|gap| gap.session_id.0 == Some(session_id) && gap.to_sequence.0.is_none())
            .count()
    }

    /// The migration that failed nine times and then can be made is a journal that is read, not one
    /// that is given up: the session is finished from its journal and no gap is recorded. One that
    /// fails the tenth time too is finished with gaps. The tries are the same for both.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_migration_that_succeeds_on_the_last_try_is_read_and_not_given_up() {
        let tries = usize::try_from(FAILED_MIGRATION_TRIES).expect("a small count");
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let journal = temp.environment().state_dir().join("closed.sqlite3");
        let reach = Scripted::new(std::iter::repeat_n(Look::Fails, tries - 1).chain([Look::Reads]))
            .reading(journal);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let mut now = 100_000_u64;

        module.session_closed_at(&reach, session_id, now).await;
        tried_until(&module, &reach, session_id, &mut now, tries).await;
        assert_eq!(
            reach.looks(),
            tries,
            "the tenth try is the one that can read it"
        );
        assert!(module.finalised(session_id));
        assert_eq!(
            gaps_of(&module, session_id),
            0,
            "it was read to its end, and not given up with gaps"
        );
    }

    /// The tries are used up when the migration has failed the tenth time even if the store cannot
    /// take the gaps that end the session just then: the next look that finds it failing ends it
    /// with gaps, with no new set of tries.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_store_that_cannot_take_the_gaps_does_not_give_the_session_new_tries() {
        let tries = usize::try_from(FAILED_MIGRATION_TRIES).expect("a small count");
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let reach = Scripted::new([Look::Fails]);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let mut now = 100_000_u64;

        module.session_closed_at(&reach, session_id, now).await;
        tried_until(&module, &reach, session_id, &mut now, tries - 1).await;
        assert_eq!(reach.looks(), tries - 1);

        // The store fails for the tenth try: a thread that held its lock panicked.
        let poisoning = Arc::clone(&module);
        let _ = std::thread::spawn(move || {
            let _held = poisoning.store.lock().expect("the store");
            panic!("the store's holder failed");
        })
        .join();
        now += u64::try_from(module.closure_retry_wait(now).as_millis()).unwrap_or(u64::MAX);
        module.finish_again_at(&reach, now).await;
        assert_eq!(reach.looks(), tries);
        assert!(
            module.origins().unfinished.contains(&session_id),
            "the store could not take the gaps, so the session is still to be finished"
        );

        module.store.clear_poison();
        now += u64::try_from(module.closure_retry_wait(now).as_millis()).unwrap_or(u64::MAX);
        module.finish_again_at(&reach, now).await;
        assert_eq!(reach.looks(), tries + 1);
        assert!(
            module.finalised(session_id),
            "the next look ends it, and does not begin the tries again"
        );
        assert!(gaps_of(&module, session_id) > 0);
    }

    /// KR-REQ-18.02: a summary is not asked for while the store still tries a journal that fails to
    /// migrate, and is once the session has been finished with gaps: the bound bounds the wait for
    /// the text too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_failing_migration_holds_a_summary_back_only_while_the_store_tries_it() {
        let tries = usize::try_from(FAILED_MIGRATION_TRIES).expect("a small count");
        let mut world = Summarised::start();
        world.record_commands(&[1_000, 1_010], true);
        let reach = Scripted::new([Look::Fails]);
        let mut now = 100_000_u64;

        world
            .module
            .session_closed_at(&reach, world.session_id, now)
            .await;
        world
            .changed_through(&reach, &owner(), &Caller::Owner)
            .await;
        assert_eq!(
            world.asked(),
            Vec::new(),
            "the store still tries the journal, so no summary is asked for"
        );

        tried_until(
            &world.module,
            &reach,
            world.session_id,
            &mut now,
            usize::MAX,
        )
        .await;
        assert!(world.module.finalised(world.session_id));
        assert!(reach.looks() >= tries);
        world
            .changed_through(&reach, &owner(), &Caller::Owner)
            .await;
        assert_eq!(
            world.asked().len(),
            1,
            "once the session is finished with gaps the text is not waited for"
        );
    }

    fn module(temp: &kr_ipc::testing::TempHost) -> Arc<AttentionModule> {
        Arc::new(
            AttentionModule::open(
                &temp.environment(),
                kr_ipc::identity::boot_identity().expect("a boot identity"),
            )
            .expect("the store opens"),
        )
    }

    /// A module whose leases of released text are held to `clock`, which the test moves.
    fn module_held_to(
        temp: &kr_ipc::testing::TempHost,
        clock: &kr_ipc::clock::ManualSharedClock,
    ) -> Arc<AttentionModule> {
        Arc::new(
            AttentionModule::open(
                &temp.environment(),
                kr_ipc::identity::boot_identity().expect("a boot identity"),
            )
            .expect("the store opens")
            .on_clock(Arc::new(clock.clone())),
        )
    }

    /// A link for one session of `module`, put in place as the session's, and the far end of its
    /// connection for the test to play the worker.
    async fn linked(
        temp: &kr_ipc::testing::TempHost,
        display: u64,
        module: &Arc<AttentionModule>,
        session_id: SessionId,
    ) -> (Arc<Link>, FrameReader, FrameWriter) {
        let endpoint = temp
            .environment()
            .worker_endpoint(DisplayNumber::new(display))
            .expect("an endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds");
        let accepting = tokio::spawn(async move { listener.accept().await.expect("accepts").0 });
        let near = kr_ipc::endpoint::Connection::connect(&endpoint)
            .await
            .expect("connects");
        let far = accepting.await.expect("accepted");
        let (near_reader, near_writer) = kr_ipc::framed::split(near, StreamKind::Control);
        let (far_reader, far_writer) = kr_ipc::framed::split(far, StreamKind::Control);
        let link = Arc::new(Link::new(
            kr_ipc::client::LinkWriter::over(kr_protocol::retained::Level::this(), near_writer),
            session_id,
            Arc::downgrade(module),
        ));
        module.origins().links.insert(session_id, Arc::clone(&link));
        tokio::spawn(Link::read_loop(
            Arc::clone(&link),
            kr_ipc::client::LinkReader::over(kr_protocol::retained::Level::this(), near_reader),
        ));
        (link, far_reader, far_writer)
    }

    /// The end of a lease a worker issues now.
    fn lease_from_now() -> U64 {
        U64::new(kr_ipc::clock::boot_elapsed_ms() + kr_protocol::attention::ATTENTION_TEXT_LEASE_MS)
    }

    /// A page carrying one question a verified source asked.
    fn question_page(session_id: SessionId) -> AttentionSourcePage {
        let now = TimestampMs::new(kr_ipc::now_ms().get());
        AttentionSourcePage {
            request_id: RequestId::new(1),
            built_at_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms()),
            questions: AttentionQuestionSlice {
                head: U64::new(1),
                records: vec![AttentionQuestionRecord {
                    sequence: U64::new(1),
                    kind: QuestionEventKind::Created,
                    question_id: QuestionId::new(kr_ipc::new_uuid()),
                    session_id,
                    verified: true,
                    pending_since_ms: now,
                    recorded_at_ms: now,
                    text: Nullable::null(),
                    quiet_item: false,
                    item_form: None,
                }],
            },
            approvals: AttentionApprovalSlice {
                head: U64::ZERO,
                records: Vec::new(),
            },
            host_events: AttentionHostSlice {
                head: U64::ZERO,
                records: Vec::new(),
            },
            receipts: Nullable::null(),
            privacy_generation: Nullable::some(U64::ZERO),
            output_floor: Nullable::null(),
        }
    }

    fn inbox_request() -> Request {
        Request {
            request_id: RequestId::new(7),
            method: Method::AttentionRead.into(),
            method_version: MethodVersion::V1,
            params: ParamsValue::from_typed(&AttentionReadParams {
                session_id: Nullable::null(),
                include_acknowledged: true,
                max_items: U64::new(50),
                after: Nullable::null(),
            })
            .expect("encodes"),
        }
    }

    fn owner() -> ActorId {
        ActorId::new("local:501").expect("an actor")
    }

    /// A session whose changes a summary is asked for, over a module that a description module is
    /// attached to. The description module's host has selected a model profile and starts no
    /// process, so what it was asked for is what the test reads from it, and what has been written
    /// is what the test puts in the store.
    struct Summarised {
        module: Arc<AttentionModule>,
        descriptions: Arc<crate::describe::DescribeModule>,
        host: crate::describe::host::tests::ByHand,
        privacy: crate::privacy::PrivacyState,
        session_id: SessionId,
        // Declared last: the directory is removed after every field above has let go of its files.
        temp: kr_ipc::testing::TempHost,
    }

    impl Summarised {
        fn start() -> Self {
            let temp = kr_ipc::testing::TempHost::create();
            let module = module(&temp);
            let descriptions = Arc::new(
                crate::describe::DescribeModule::open(temp.environment().state_dir())
                    .expect("the description store"),
            );
            let host = crate::describe::host::tests::ByHand::selecting();
            descriptions
                .set_host(host.handle())
                .expect("the first host");
            let privacy = crate::privacy::PrivacyState::default();
            module.attach_privacy(privacy.clone());
            module.attach_descriptions(Arc::clone(&descriptions));
            Self {
                temp,
                module,
                descriptions,
                host,
                privacy,
                session_id: SessionId::new(kr_ipc::new_uuid()),
            }
        }

        /// Puts in the description store a summary of the session's changes from the cursor `from`
        /// to the cursor `to`, as the host's profile wrote it in the generation in force.
        fn write_summary(&self, from: u64, to: u64, text: &str) {
            let handle = self.host.handle();
            let profile = handle.profile().expect("the host selected a profile");
            self.descriptions
                .store()
                .publish_summary(&kr_describe::summary::SummaryRecord {
                    session_id: self.session_id,
                    cursor: kr_describe::context::CursorInterval::new(from, to),
                    from_ms: 1_000,
                    to_ms: 1_010,
                    text: kr_describe::metadata::SummaryText::new(text).expect("a summary"),
                    profile_id: profile.profile_id().to_owned(),
                    profile_revision: profile.revision(),
                    generation: self.privacy.now().generation,
                    produced_at_ms: 1,
                })
                .expect("the summary is kept");
        }

        /// Records one command that completed in the session for each moment given, in the order
        /// given. The text of a change a session's own event gave is read from its worker; the
        /// text of one the host recorded is the host's own words.
        fn record_commands(&self, moments: &[u64], from_the_session: bool) {
            let events: Vec<kr_attention::SourceEvent> = moments
                .iter()
                .zip(1_u64..)
                .map(|(at_ms, sequence)| {
                    let cursor = if from_the_session {
                        EventCursor::in_session(
                            self.session_id,
                            AttentionSource::HostEvents,
                            sequence,
                        )
                    } else {
                        EventCursor::new(AttentionSource::Semantic, sequence)
                    };
                    kr_attention::SourceEvent::new(
                        cursor,
                        TimestampMs::new(*at_ms),
                        kr_attention::EventKind::CommandCompleted {
                            session_id: self.session_id,
                            command: "cargo test".to_owned(),
                            exit_code: 0,
                        },
                    )
                })
                .collect();
            self.module
                .observe(&events)
                .expect("the events are recorded");
        }

        /// A read of what changed in the session that asks for a summary.
        fn visit_changed(&self) -> Request {
            Request {
                request_id: RequestId::new(7),
                method: Method::VisitChanged.into(),
                method_version: MethodVersion::V1,
                params: ParamsValue::from_typed(&VisitChangedParams {
                    session_id: self.session_id,
                    max_changes: U64::new(50),
                    summarise: true,
                })
                .expect("encodes"),
            }
        }

        /// What `caller` is answered when it asks what changed and asks for a summary.
        async fn changed_for(&self, actor: &ActorId, caller: &Caller) -> VisitChangedResult {
            self.changed_through(&Stub { unaccounted: false }, actor, caller)
                .await
        }

        /// What `caller` is answered as [`Self::changed_for`] has it, with the session's text read
        /// through `reach`.
        async fn changed_through(
            &self,
            reach: &dyn Reach,
            actor: &ActorId,
            caller: &Caller,
        ) -> VisitChangedResult {
            self.module
                .read(reach, caller, actor, &self.visit_changed())
                .await
                .expect("the changes are served")
                .to_typed()
                .expect("decodes")
        }

        /// The summaries the daemon has asked the description host for, in the order it asked.
        fn asked(&mut self) -> Vec<kr_describe::summary::SummaryAsk> {
            self.host.asked_summaries()
        }
    }

    /// A paired device whose grant's history starts at `bound`.
    fn device_from(bound: u64) -> Caller {
        Caller::Device {
            grant_id: GrantId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16])),
            session_view: true,
            automation_manage: false,
            host_manage: false,
            items_readable: false,
            environments: kr_protocol::grant::EnvironmentSelector::Any,
            sessions: kr_protocol::grant::SessionSelector::Any,
            history: HistoryFilter::new(ViewerScope::from_history(
                &kr_protocol::grant::HistoryScope {
                    lower_bound_ms: Nullable::some(TimestampMs::new(bound)),
                    include_live_screen: false,
                    named_questions: kr_protocol::scalars::CanonicalSet::new(),
                    named_approvals: kr_protocol::scalars::CanonicalSet::new(),
                },
                true,
            )),
            floors: Floors::default(),
        }
    }

    /// One record of a question's transition, marked as an item's or not.
    fn question_record(kind: QuestionEventKind, quiet_item: bool) -> AttentionQuestionRecord {
        let now = TimestampMs::new(1_000);
        AttentionQuestionRecord {
            sequence: U64::new(1),
            kind,
            question_id: QuestionId::new(kr_protocol::scalars::Uuid::from_bytes([2; 16])),
            session_id: SessionId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16])),
            verified: true,
            pending_since_ms: now,
            recorded_at_ms: now,
            text: Nullable::null(),
            quiet_item,
            item_form: None,
        }
    }

    #[test]
    fn an_item_record_becomes_an_item_event_and_ends_as_a_question_does() {
        let session_id = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16]));
        let created = |quiet_item| {
            question_event(
                session_id,
                &question_record(QuestionEventKind::Created, quiet_item),
            )
            .kind
        };
        assert!(matches!(created(true), EventKind::ItemPending { .. }));
        assert!(matches!(created(false), EventKind::QuestionPending { .. }));
        for kind in [QuestionEventKind::Cancelled, QuestionEventKind::Expired] {
            let ended = question_event(session_id, &question_record(kind, true)).kind;
            assert!(
                matches!(
                    ended,
                    EventKind::QuestionResolved {
                        answered: false,
                        ..
                    }
                ),
                "{kind:?}"
            );
        }
    }

    /// A file item's record raises no entry of the inbox here, and a link item's record, whether it
    /// names its form or an older worker's record names none, raises the entry it always did.
    #[test]
    fn a_file_item_record_raises_no_entry_and_a_link_item_record_raises_one() {
        let session_id = SessionId::new(kr_protocol::scalars::Uuid::from_bytes([3; 16]));
        let created = |item_form| {
            question_event(
                session_id,
                &AttentionQuestionRecord {
                    item_form,
                    ..question_record(QuestionEventKind::Created, true)
                },
            )
            .kind
        };
        assert!(matches!(
            created(Some(kr_protocol::question::ItemForm::File)),
            EventKind::Observed
        ));
        assert!(matches!(
            created(Some(kr_protocol::question::ItemForm::Link)),
            EventKind::ItemPending { .. }
        ));
        assert!(matches!(created(None), EventKind::ItemPending { .. }));
    }

    #[test]
    fn only_a_device_caller_can_be_made_to_read_items_and_it_starts_not_reading_them() {
        let reads = |caller: &Caller| {
            caller.view(|viewer| matches!(viewer, Viewer::Device(scope) if scope.items_readable))
        };
        assert!(!reads(&device_from(0)), "a device caller starts without");
        assert!(reads(&device_from(0).reading_items(true)));
        assert!(!reads(
            &device_from(0).reading_items(true).reading_items(false)
        ));
        // The owner at this machine is a local caller: no door of its own turns this on.
        assert!(!reads(&Caller::Owner.reading_items(true)));
        assert!(matches!(Caller::Owner.reading_items(true), Caller::Owner));
    }

    /// KR-REQ-18.02 and KR-REQ-10.49: a summary is generated text, written from the session text
    /// the changes name, and the moments the log holds are when the host observed the changes and
    /// not when that text was produced. So a paired device whose grant has a history bound is
    /// served none and asks for none, however early the bound; one whose grant reaches every
    /// moment, as an owner's own device does, is asked for the interval as the owner is, with the
    /// moments of its earliest and latest change.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_summary_is_for_a_device_that_reaches_every_moment_and_for_none_with_a_bound() {
        let mut world = Summarised::start();
        world.record_commands(&[2_000, 1_000, 1_500], false);
        let reader = ActorId::new("test:device").expect("an actor");

        for bound in [1_500, 1_000, 1] {
            let device = world.changed_for(&reader, &device_from(bound)).await;
            assert!(device.summary.0.is_none(), "a grant from {bound}");
        }
        assert_eq!(world.asked(), Vec::new(), "a bound asks for nothing");

        world.changed_for(&reader, &device_from(0)).await;
        let asked = world.asked();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(
            (asked[0].interval.from, asked[0].interval.to),
            (0, 3),
            "the interval the log holds"
        );
        assert_eq!((asked[0].from_ms, asked[0].to_ms), (1_000, 2_000));
    }

    /// The acknowledgement of a visit to the world's session that carries `cursor`.
    fn visit_acknowledgement(world: &Summarised, request_id: u64, cursor: U64) -> MutationRequest {
        MutationRequest {
            request_id: RequestId::new(request_id),
            method: Method::VisitAcknowledge.into(),
            method_version: MethodVersion::V1,
            action_id: kr_protocol::ids::ActionId::new(kr_ipc::new_uuid()),
            grant_id: Nullable::null(),
            target: kr_protocol::envelope::ActionTarget::environment(world.temp.environment_id()),
            expected: ParamsValue::empty(),
            action_window_id: kr_protocol::ids::ActionWindowId::new("test").expect("a window"),
            requested_ttl_ms: kr_protocol::scalars::DurationMs::new(60_000),
            params: ParamsValue::from_typed(&VisitAcknowledgeParams {
                session_id: world.session_id,
                acknowledged_cursor: cursor,
                views: Vec::new(),
            })
            .expect("encodes"),
        }
    }

    /// KR-REQ-10.49: the answer to a review's acknowledgement is kept in the host's own numbers
    /// and written, each time it is given, in the numbers of the caller that gets it. The owner is
    /// answered the host's own; a device whose history starts at a moment is answered the host's
    /// number for a version plus the offset that its own bound draws, so a repeat under a later
    /// bound is numbered by that bound; an acknowledgement of a version below the first one the
    /// repeating caller's history reaches is not shown to it, and a version recorded below that
    /// first one is answered as a subject the host never held.
    #[test]
    fn a_review_acknowledgement_is_answered_in_the_numbers_of_the_caller_that_gets_it() {
        use kr_protocol::attention::ReviewState;

        let world = Summarised::start();
        let change_set_id = kr_protocol::ids::ChangeSetId::new(kr_ipc::new_uuid());
        let subject = ReviewSubject::ChangeSet {
            session_id: world.session_id,
            change_set_id,
        };
        let recorded = ReviewAcknowledgeResult {
            actor_id: ActorId::new("test:device").expect("an actor"),
            review: ReviewState {
                subject: subject.clone(),
                current_version: U64::new(5),
                acknowledged_version: Nullable::some(U64::new(3)),
                acknowledged_at_ms: Nullable::some(TimestampMs::new(7)),
                outstanding: true,
            },
            revision: U64::new(1),
        };
        let mutation = MutationRequest {
            params: ParamsValue::from_typed(&ReviewAcknowledgeParams {
                session_id: world.session_id,
                subject,
                version: U64::new(3),
            })
            .expect("encodes"),
            ..visit_acknowledgement(&world, 5, U64::new(0))
        };
        let answer = ParamsValue::from_typed(&recorded).expect("encodes");
        let offset = |bound: u64| {
            world
                .module
                .store()
                .expect("the store")
                .engine()
                .expect("the store is this owner's")
                .key_secret()
                .change_set_offset(change_set_id, bound)
        };
        let reaching = |bound: u64, floor: u64| {
            device_from(bound).with_floors_table(
                BTreeMap::from([(change_set_id, Some(floor))]),
                BTreeSet::new(),
            )
        };
        let given = |caller: &Caller| {
            world
                .module
                .shown_review(caller, &mutation, answer.clone())
                .map(|value| {
                    value
                        .to_typed::<ReviewAcknowledgeResult>()
                        .expect("decodes")
                        .review
                })
        };

        assert_eq!(
            given(&Caller::Owner).expect("the owner is answered"),
            recorded.review,
            "the owner is answered the host's own"
        );
        let early = given(&reaching(1_500, 2)).expect("a version at or above the first");
        assert_eq!(early.current_version, U64::new(5 + offset(1_500)));
        assert_eq!(
            early.acknowledged_version,
            Nullable::some(U64::new(3 + offset(1_500)))
        );
        assert!(early.outstanding);
        let later = given(&reaching(2_500, 4)).expect("the current version is still reached");
        assert_eq!(later.current_version, U64::new(5 + offset(2_500)));
        assert_ne!(
            offset(1_500),
            offset(2_500),
            "another bound is another offset"
        );
        assert_eq!(
            later.acknowledged_version,
            Nullable::null(),
            "a version below the first one the caller reaches is not shown to it"
        );
        assert_eq!(later.acknowledged_at_ms, Nullable::null());
        assert!(later.outstanding, "and the work stays outstanding");
        let refused = given(&reaching(3_500, 6))
            .expect_err("a version recorded below the first one the caller reaches");
        assert_eq!(refused.code, ErrorCode::InvalidArgument);
        assert!(
            refused.message.contains("holds no review subject"),
            "{refused:?}"
        );
        assert!(
            given(&device_from(3_500)).is_err(),
            "a change set whose first version the host did not read is shown nothing of"
        );
    }

    /// KR-REQ-10.49: the number shown to a device whose view was empty is refused once a change it
    /// cannot read has been recorded, because its view starts further on, and the refusal tells it
    /// to read its view again: it does not say the host never gave it that number.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_number_shown_to_an_empty_view_is_refused_with_a_reason_that_holds_after_a_change_it_cannot_read()
     {
        let world = Summarised::start();
        world.record_commands(&[1_000, 2_000], false);
        let reader = ActorId::new("test:device").expect("an actor");
        let device = device_from(5_000);
        let shown = world.changed_for(&reader, &device).await.from_cursor;
        let check = || {
            world.module.check_mutation(
                &device,
                &reader,
                &visit_acknowledgement(&world, 11, shown),
                Method::VisitAcknowledge,
            )
        };
        check().expect("the number an empty view was shown is taken");

        // One more change, recorded now and dated before the device's history starts.
        world.record_commands(&[1_000, 2_000, 3_000], false);
        let refused = check().expect_err("the view now starts further on");
        assert_eq!(refused.code, ErrorCode::InvalidArgument);
        assert!(
            refused.message.contains("view again"),
            "the refusal says to read the view again: {}",
            refused.message
        );
    }

    /// KR-REQ-10.49: an acknowledgement of a visit is kept as the log's own cursor and answered in
    /// the numbers of the caller that asks for it, so a repeat of the action is numbered by the
    /// bound of the caller that repeats it: the owner is answered the log's own cursor, a device the
    /// number it was shown, and a device with a later bound that bound's number.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_repeated_acknowledgement_is_answered_in_the_numbers_of_the_caller_that_repeats_it() {
        let world = Summarised::start();
        world.record_commands(&[1_000, 2_000, 3_000], false);
        let reader = ActorId::new("test:device").expect("an actor");
        let early = device_from(1_500);
        let late = device_from(2_500);
        let shown_early = world.changed_for(&reader, &early).await.to_cursor;
        let shown_late = world.changed_for(&reader, &late).await.to_cursor;
        assert_ne!(shown_early, shown_late, "each bound has numbers of its own");

        // An action is performed the way the store performs it: with the log's own cursor.
        let reading = world.module.reading();
        let performed = |actor: &ActorId, request_id: u64, cursor: u64| -> MutationRequest {
            let mutation = visit_acknowledgement(&world, request_id, shown_early);
            let key = action_key(actor, &mutation, Method::VisitAcknowledge).expect("a key");
            early
                .view(|viewer| {
                    world.module.store().expect("the store").perform(
                        &key,
                        Mutation::Visit {
                            viewer,
                            session_id: world.session_id,
                            cursor,
                            views: Vec::new(),
                        },
                        reading,
                        || Ok(()),
                        |answer| encode_answer(answer, reading),
                    )
                })
                .expect("the store performs the action");
            mutation
        };
        let answered = |actor: &ActorId, mutation: &MutationRequest, caller: &Caller| -> u64 {
            let ControlFrame::Response(Response {
                outcome: Outcome::Ok(value),
                ..
            }) = world
                .module
                .retained(caller, actor, mutation, Method::VisitAcknowledge)
                .now_or_never()
                .expect("a repeat of a visit's acknowledgement does not wait")
                .expect("the store holds the action")
                .copied()
                .into_answer_for_test()
            else {
                panic!("the repeat is answered");
            };
            value
                .to_typed::<VisitAcknowledgeResult>()
                .expect("decodes")
                .acknowledged_cursor
                .get()
        };

        let at_the_end = performed(&reader, 9, 3);
        assert_eq!(
            answered(&reader, &at_the_end, &Caller::Owner),
            3,
            "the owner is answered the log's own"
        );
        assert_eq!(answered(&reader, &at_the_end, &early), shown_early.get());
        assert_eq!(
            answered(&reader, &at_the_end, &late),
            shown_late.get(),
            "numbered by the later bound"
        );

        // An action recorded at a place before the history of the caller that repeats it is
        // answered as the place its history starts at, which is where that caller's first view
        // starts, and not as a number that says how many changes the place lies after.
        let starter = ActorId::new("test:starter").expect("an actor");
        let newcomer = ActorId::new("test:newcomer").expect("an actor");
        let at_the_start = performed(&starter, 10, 0);
        for caller in [&early, &late] {
            assert_eq!(
                answered(&starter, &at_the_start, caller),
                world.changed_for(&newcomer, caller).await.from_cursor.get(),
            );
        }
    }

    /// KR-REQ-09.09: a repeat asked of a store that cannot be asked is told that what became of the
    /// action is not known, and is not taken for a first request: the store holds the record of
    /// every action it performed, and a request that is admitted as a new one is refused for its
    /// window in place of the answer its first attempt left.
    #[test]
    fn a_repeat_asked_of_a_store_that_cannot_be_asked_is_told_the_outcome_is_unknown() {
        let world = Summarised::start();
        let module = Arc::clone(&world.module);
        let poisoned = std::thread::spawn(move || {
            let _held = module.store().expect("the store");
            panic!("a panic while the store is held, which poisons its lock");
        })
        .join();
        assert!(poisoned.is_err(), "the store's lock is poisoned");
        let actor = ActorId::new("test:device").expect("an actor");
        let told = world
            .module
            .retained(
                &Caller::Owner,
                &actor,
                &visit_acknowledgement(&world, 11, U64::new(0)),
                Method::VisitAcknowledge,
            )
            .now_or_never()
            .expect("a repeat of a visit's acknowledgement does not wait")
            .expect("a repeat the store cannot be asked about is answered")
            .copied()
            .into_answer_for_test();
        let ControlFrame::Response(Response {
            outcome: Outcome::Error(error),
            ..
        }) = told
        else {
            panic!("the repeat is refused: {told:?}");
        };
        assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{error:?}");
    }

    /// KR-REQ-18.02: the callers whose history reaches every moment are the owner and a device
    /// whose grant starts at the beginning of time, and no device with a later bound.
    #[test]
    fn only_a_caller_with_no_bound_reaches_every_moment() {
        assert!(Caller::Owner.reaches_every_moment());
        assert!(device_from(0).reaches_every_moment());
        assert!(!device_from(1).reaches_every_moment());
        assert!(!device_from(1_000).reaches_every_moment());
    }

    /// KR-REQ-18.02: a summary is asked for from the page the answer carries it beside. A visit
    /// that is recorded while the answer waits for session text moves the cursor the changes are
    /// read from, and the interval frozen with the page is the one the summary is asked for.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_summary_is_asked_for_over_the_interval_its_page_was_read_from() {
        let mut world = Summarised::start();
        world.record_commands(&[1_000, 1_010], false);
        let (arrived, go) = world.module.after_page.arm();
        let reading = {
            let module = Arc::clone(&world.module);
            let request = world.visit_changed();
            tokio::spawn(async move {
                module
                    .read(
                        &Stub { unaccounted: false },
                        &Caller::Owner,
                        &owner(),
                        &request,
                    )
                    .await
            })
        };
        tokio::task::spawn_blocking(move || arrived.recv())
            .await
            .expect("the wait ends")
            .expect("the read reached its page");
        // The person visits while the read waits: the first cursor of what changed moves on.
        world
            .module
            .store()
            .expect("the store")
            .acknowledge_visit(&owner(), &Viewer::Owner, world.session_id, 1, Vec::new())
            .expect("the visit is recorded");
        go.send(()).expect("the read goes on");
        let served: VisitChangedResult = reading
            .await
            .expect("the read finishes")
            .expect("the changes are served")
            .to_typed()
            .expect("decodes");

        assert_eq!(served.from_cursor, U64::new(0));
        let asked = world.asked();
        assert_eq!(asked.len(), 1, "{asked:?}");
        assert_eq!(
            (asked[0].interval.from, asked[0].interval.to),
            (0, 2),
            "the interval of the page, not of the visit that came after it"
        );
    }

    /// A reach whose closed journal can be read, as it can once nothing holds it back.
    struct Readable {
        path: std::path::PathBuf,
        /// Whether privacy mode's cleanup of the session is owed.
        owed: bool,
    }

    impl Reach for Readable {
        fn connect<'a>(
            &'a self,
            _worker: &'a KnownWorker,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>
        {
            Box::pin(async { Err(ControllerError::supervision("this test connects nothing")) })
        }

        fn unaccounted<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn cleanup_owed<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            let owed = self.owed;
            Box::pin(async move { owed })
        }

        fn closed_journal(&self, _session_id: SessionId) -> ClosedJournal {
            ClosedJournal::Open(Box::new(
                kr_worker::journal::Journal::open(&self.path).expect("the journal opens"),
            ))
        }

        fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
            None
        }
    }

    /// KR-REQ-18.02: a summary is written from the text of the changes it covers, and one written
    /// while that text is only held back for now would reach the head and be served for the
    /// interval from then on. So none is asked for while the closed journal the text is read from
    /// is held back, and the next read asks once it can be read. Text that no owner will ever serve
    /// does not hold a summary back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_summary_is_not_asked_for_while_the_text_it_covers_is_held_back() {
        let mut world = Summarised::start();
        world.record_commands(&[1_000, 1_010], true);
        world
            .module
            .session_closed(&HeldBack::default(), world.session_id)
            .await;
        assert!(
            world.module.origins().closing.contains(&world.session_id),
            "the session is closing, and its text is read from its journal"
        );

        world
            .changed_through(&HeldBack::default(), &owner(), &Caller::Owner)
            .await;
        assert_eq!(
            world.asked(),
            Vec::new(),
            "the text is held back, so no summary is asked for"
        );

        let readable = Readable {
            path: world.temp.environment().state_dir().join("closed.sqlite3"),
            owed: false,
        };
        world
            .changed_through(&readable, &owner(), &Caller::Owner)
            .await;
        assert_eq!(world.asked().len(), 1, "once it can be read, it is");

        let mut never = Summarised::start();
        never.record_commands(&[1_000, 1_010], true);
        never
            .module
            .session_closed(&Stub { unaccounted: false }, never.session_id)
            .await;
        never
            .changed_through(&Stub { unaccounted: false }, &owner(), &Caller::Owner)
            .await;
        assert_eq!(
            never.asked().len(),
            1,
            "control: text that cannot be read at all does not hold a summary back"
        );
    }

    /// KR-REQ-18.02: a finished session's text is not served while privacy mode's cleanup of the
    /// session is owed, and that is a hold for now: a summary written without the text would
    /// reach the head and be served for the interval from then on, so none is asked for until the
    /// cleanup is done. Nothing follows a worker or a closure of a finished session, so only the
    /// cleanup holds its text back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_summary_is_not_asked_for_while_privacy_modes_cleanup_of_a_finished_session_is_owed()
    {
        let mut world = Summarised::start();
        world.record_commands(&[1_000, 1_010], true);
        let path = world.temp.environment().state_dir().join("closed.sqlite3");
        let readable = |owed: bool| Readable {
            path: path.clone(),
            owed,
        };

        world
            .module
            .session_closed(&readable(false), world.session_id)
            .await;
        assert!(
            world.module.finalised(world.session_id),
            "the session is finished"
        );
        {
            let origins = world.module.origins();
            assert!(
                !origins.ended.contains(&world.session_id)
                    && !origins.watched.contains(&world.session_id)
                    && !origins.workers.contains_key(&world.session_id),
                "and the store follows no worker or closure of it"
            );
        }

        world
            .changed_through(&readable(true), &owner(), &Caller::Owner)
            .await;
        assert_eq!(
            world.asked(),
            Vec::new(),
            "the cleanup is owed, so the text is held back and no summary is asked for"
        );

        world
            .changed_through(&readable(false), &owner(), &Caller::Owner)
            .await;
        assert_eq!(
            world.asked().len(),
            1,
            "once the cleanup is done, the text is read and a summary is asked for"
        );
    }

    /// How the worker at the far end of a session's link treats the requests for text.
    #[derive(Clone, Copy, Debug)]
    enum Worker {
        /// Answers each with the text of every record.
        Answers,
        /// Refuses each in a way the next request may cure: its own journal could not be read.
        CannotReadItsJournal,
        /// Refuses each in a way that repeats.
        RefusesTheRequest,
        /// Ends the link when the first request arrives, without answering it.
        EndsTheLink,
        /// Answers the first request, and is replaced as the session's worker while the second is
        /// asked, which it answers too.
        IsReplacedMeanwhile,
    }

    /// How many summaries are asked for the changes of a session with a live link, and how many
    /// requests for text its worker is sent, when the worker treats the requests as `worker` says.
    /// A read of what changed asks for the text of the page first and of the summary's interval
    /// after it.
    async fn summary_asked_of(worker: Worker) -> (usize, usize) {
        let mut world = Summarised::start();
        world.record_commands(&[1_000, 1_010], true);
        let (_link, mut reader, mut writer) =
            linked(&world.temp, 1, &world.module, world.session_id).await;
        let module = Arc::clone(&world.module);
        let session_id = world.session_id;
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        let playing = tokio::spawn(async move {
            while let Ok(ControlFrame::AttentionText(request)) =
                reader.read_message::<ControlFrame>().await
            {
                let asked = counted.fetch_add(1, Ordering::SeqCst) + 1;
                let frame = match worker {
                    Worker::EndsTheLink => return,
                    Worker::CannotReadItsJournal => ControlFrame::Response(Response {
                        request_id: request.request_id,
                        outcome: Outcome::Error(ProtocolError::new(
                            ErrorCode::StorageUnavailable,
                            "the journal could not be read",
                        )),
                    }),
                    Worker::RefusesTheRequest => ControlFrame::Response(Response {
                        request_id: request.request_id,
                        outcome: Outcome::Error(ProtocolError::new(
                            ErrorCode::InvalidArgument,
                            "ask for fewer records",
                        )),
                    }),
                    Worker::Answers | Worker::IsReplacedMeanwhile => {
                        if matches!(worker, Worker::IsReplacedMeanwhile) && asked == 2 {
                            // What closing the session does to its link, as the answer is given.
                            let mut origins = module.origins();
                            origins.links.remove(&session_id);
                            origins.ended.insert(session_id);
                        }
                        ControlFrame::AttentionTextAnswer(Box::new(AttentionTextAnswer {
                            request_id: request.request_id,
                            privacy_generation: Nullable::some(U64::ZERO),
                            release_until_boot_ms: lease_from_now(),
                            texts: request
                                .records
                                .iter()
                                .map(|record| AttentionRecordText {
                                    source: record.source,
                                    sequence: record.sequence,
                                    text: Nullable::some(format!(
                                        "record {}",
                                        record.sequence.get()
                                    )),
                                })
                                .collect(),
                        }))
                    }
                };
                if writer.write_message(&frame).await.is_err() {
                    return;
                }
            }
        });
        world
            .changed_through(&Stub { unaccounted: false }, &owner(), &Caller::Owner)
            .await;
        playing.abort();
        (world.asked().len(), requests.load(Ordering::SeqCst))
    }

    /// KR-REQ-18.02: a summary is written from the text of the changes it covers, and one written
    /// without text that is only absent for now would reach the head and be served for the interval
    /// from then on. So none is asked for while a live worker gives no answer, its link ends first,
    /// it cannot read its journal, or it is replaced as the answer is given; the next read asks
    /// again. A worker that answers, and one that refuses in a way that repeats, do not hold it back.
    /// A worker that gave no answer to the page of changes is not asked again for the summary, so a
    /// silent worker costs the read one wait.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_summary_is_not_asked_for_while_a_live_workers_text_is_missing_for_now() {
        for (worker, summaries, requests) in [
            (Worker::EndsTheLink, 0, 1),
            (Worker::CannotReadItsJournal, 0, 1),
            (Worker::IsReplacedMeanwhile, 0, 2),
            (Worker::Answers, 1, 2),
            (Worker::RefusesTheRequest, 1, 2),
        ] {
            assert_eq!(
                summary_asked_of(worker).await,
                (summaries, requests),
                "a worker that {worker:?}"
            );
        }
    }

    /// KR-REQ-18.02: a session whose closure the store has begun and whose journal it has not yet
    /// read has no owner for its text for a moment, and a summary written then would stand. A
    /// session the store follows nothing of has no owner to wait for, so it holds nothing back.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_summary_is_not_asked_for_while_a_closing_session_has_no_owner_for_its_text() {
        for (followed, asked) in [(true, 0), (false, 1)] {
            let mut world = Summarised::start();
            world.record_commands(&[1_000, 1_010], true);
            if followed {
                world.module.origins().ended.insert(world.session_id);
            }
            world
                .changed_through(&Stub { unaccounted: false }, &owner(), &Caller::Owner)
                .await;
            assert_eq!(
                world.asked().len(),
                asked,
                "a session the store follows: {followed}"
            );
        }
    }

    /// The summary an answer to a read of what changed carries, when it carries one.
    fn summary_in(frame: &ControlFrame) -> Option<kr_protocol::attention::ChangeSummary> {
        let ControlFrame::Response(response) = frame else {
            panic!("a response");
        };
        let Outcome::Ok(value) = &response.outcome else {
            panic!("the read was refused");
        };
        value
            .to_typed::<VisitChangedResult>()
            .expect("decodes")
            .summary
            .0
    }

    /// KR-REQ-18.02 and KR-REQ-24.11: an answer that carries a summary is written only while the
    /// privacy state it was decided under holds. One that is held while privacy mode is enabled is
    /// taken back, and the same answer without the summary is written instead, as it is for an
    /// answer that carries session text. The control is the same answer written while nothing has
    /// changed.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_held_while_privacy_mode_is_enabled_carries_no_summary() {
        let world = Summarised::start();
        world.record_commands(&[1_000, 1_010], false);
        world.write_summary(0, 2, "Two commands ran");
        let read = || async {
            world
                .module
                .read_released(
                    &Stub { unaccounted: false },
                    &Caller::Owner,
                    &owner(),
                    &world.visit_changed(),
                )
                .await
        };

        let held = read().await;
        assert_eq!(
            summary_in(&held.frame).map(|summary| summary.text),
            Some("Two commands ran".to_owned()),
            "the answer carries the summary"
        );
        let (mut writer, mut reader) = owner_connection(&world.temp, 1).await;
        let unchanged = read().await;
        world
            .module
            .write_released_held(&mut writer, StreamKind::Control, unchanged, None)
            .await
            .expect("the answer is written");
        let written = reader.read_message::<ControlFrame>().await.expect("read");
        assert!(summary_in(&written).is_some(), "nothing changed");

        world.privacy.set(crate::privacy::Published {
            generation: kr_worker::privacy::PrivacyGeneration::new(1),
            private: true,
            ..crate::privacy::Published::default()
        });
        world
            .module
            .write_released_held(&mut writer, StreamKind::Control, held, None)
            .await
            .expect("the answer without the summary is written");
        let written = reader.read_message::<ControlFrame>().await.expect("read");
        assert_eq!(summary_in(&written), None, "privacy mode was enabled");
        let ControlFrame::Response(Response {
            outcome: Outcome::Ok(value),
            ..
        }) = written
        else {
            panic!("a response");
        };
        assert_eq!(
            value
                .to_typed::<VisitChangedResult>()
                .expect("decodes")
                .changes
                .len(),
            2,
            "the changes are what they were"
        );
    }

    /// A page carrying only the broker transitions in `records`, past the cursor `from`.
    fn approval_page(records: Vec<AttentionApprovalRecord>) -> AttentionSourcePage {
        AttentionSourcePage {
            approvals: AttentionApprovalSlice {
                head: records.last().map_or(U64::ZERO, |last| last.sequence),
                records,
            },
            ..question_page_without_a_question()
        }
    }

    /// An empty page of a session whose sources hold nothing.
    fn question_page_without_a_question() -> AttentionSourcePage {
        AttentionSourcePage {
            questions: AttentionQuestionSlice {
                head: U64::ZERO,
                records: Vec::new(),
            },
            ..question_page(SessionId::new(kr_ipc::new_uuid()))
        }
    }

    /// One broker transition as a page carries it.
    fn transition(
        sequence: u64,
        resource: PendingResourceId,
        state: PendingState,
        approval: bool,
        interpreted: bool,
    ) -> AttentionApprovalRecord {
        AttentionApprovalRecord {
            sequence: U64::new(sequence),
            resource_id: resource,
            state,
            approval,
            interpreted,
            recorded_at_ms: TimestampMs::new(kr_ipc::now_ms().get()),
        }
    }

    /// KR-REQ-25.01: the broker's transitions of a pending approval raise and end the session's
    /// pending-approval item. The transition that interpreted the approval raises it, once: the
    /// recorded request before it is no approval, and a claim taken and given back, which makes the
    /// approval pending again, is not a second raise. A terminal state ends it. A request nothing
    /// interpreted raises nothing at any point, and the cursor moves past every record.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_interpreted_approval_is_pending_until_its_end_and_raised_once() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
        let approval = PendingResourceId::new(kr_ipc::new_uuid());
        let request = PendingResourceId::new(kr_ipc::new_uuid());
        let pending_approvals = |module: &Arc<AttentionModule>| {
            module
                .store()
                .expect("the store")
                .inbox(&owner(), &Viewer::Owner, true)
                .expect("the inbox")
                .into_iter()
                .filter(|item| item.rule == kr_protocol::attention::AttentionRule::PendingApproval)
                .collect::<Vec<_>>()
        };

        // Recorded, interpreted, claimed and given back, with a request nothing interprets beside it.
        let taken = module
            .take_page(
                session_id,
                &link,
                Cursors::default(),
                &approval_page(vec![
                    transition(1, approval, PendingState::Pending, false, false),
                    transition(2, request, PendingState::Pending, false, false),
                    transition(3, approval, PendingState::Pending, true, true),
                    transition(4, approval, PendingState::Claimed, true, false),
                    transition(5, approval, PendingState::Pending, true, false),
                ]),
            )
            .await
            .expect("the store answers");
        assert!(matches!(taken, Taken::Complete));
        let raised = pending_approvals(&module);
        assert_eq!(raised.len(), 1, "{raised:?}");
        assert_eq!(raised[0].session_id, Nullable::some(session_id));
        assert_eq!(
            raised[0].occurrences,
            U64::new(1),
            "a claim given back raises nothing again"
        );
        assert_eq!(
            module.cursors(session_id).expect("the cursors").approvals,
            5,
            "the cursor is past every record, those that raise nothing included"
        );

        // The approval is answered, and the request nothing interpreted is cancelled.
        let taken = module
            .take_page(
                session_id,
                &link,
                Cursors {
                    approvals: 5,
                    ..Cursors::default()
                },
                &approval_page(vec![
                    transition(6, approval, PendingState::Resolved, true, false),
                    transition(7, request, PendingState::Cancelled, false, false),
                ]),
            )
            .await
            .expect("the store answers");
        assert!(matches!(taken, Taken::Complete));
        assert!(pending_approvals(&module).is_empty(), "its end ends it");
        assert_eq!(
            module.cursors(session_id).expect("the cursors").approvals,
            7
        );
    }

    /// KR-REQ-25.01: a page of the broker's transitions that stops short of the source's head is
    /// followed at once, and a number the source never carried between two records it did carry
    /// makes the approvals raised before it uncertain without ending them: a hole in the numbering is
    /// a range the store cannot read, and an unresolved approval is not inferred resolved by it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_short_page_of_approvals_is_followed_at_once_and_a_hole_leaves_them_uncertain() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
        let approval = PendingResourceId::new(kr_ipc::new_uuid());
        let approvals = |module: &Arc<AttentionModule>| {
            module
                .store()
                .expect("the store")
                .inbox(&owner(), &Viewer::Owner, true)
                .expect("the inbox")
                .into_iter()
                .filter(|item| item.rule == kr_protocol::attention::AttentionRule::PendingApproval)
                .collect::<Vec<_>>()
        };

        // The source holds five records and this page carries three: not complete, and the
        // approval raised on it is certain.
        let mut short = approval_page(vec![
            transition(1, approval, PendingState::Pending, false, false),
            transition(2, approval, PendingState::Pending, true, true),
            transition(3, approval, PendingState::Claimed, true, false),
        ]);
        short.approvals.head = U64::new(5);
        let taken = module
            .take_page(session_id, &link, Cursors::default(), &short)
            .await
            .expect("the store answers");
        assert!(
            matches!(taken, Taken::Partial),
            "the daemon reads on at once"
        );
        let raised = approvals(&module);
        assert_eq!(raised.len(), 1);
        assert!(!raised[0].uncertain);

        // The next page continues from the cursor and ends at the head, with number four never
        // carried: the approval stays in the inbox and says the host cannot tell.
        let taken = module
            .take_page(
                session_id,
                &link,
                Cursors {
                    approvals: 3,
                    ..Cursors::default()
                },
                &approval_page(vec![transition(
                    5,
                    PendingResourceId::new(kr_ipc::new_uuid()),
                    PendingState::Pending,
                    false,
                    false,
                )]),
            )
            .await
            .expect("the store answers");
        assert!(matches!(taken, Taken::Complete));
        let after = approvals(&module);
        assert_eq!(after.len(), 1, "a hole ends nothing");
        assert!(after[0].uncertain, "and says the host cannot tell");
    }

    /// KR-REQ-25.01: a session that closes over a worker this host could not account for leaves its
    /// pending approvals in the inbox as uncertain, the same as its questions: the broker's records
    /// are one of the sources that closure marks.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pending_approval_of_a_session_closed_unaccounted_for_is_left_uncertain() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
        let approval = PendingResourceId::new(kr_ipc::new_uuid());
        module
            .take_page(
                session_id,
                &link,
                Cursors::default(),
                &approval_page(vec![transition(
                    1,
                    approval,
                    PendingState::Pending,
                    true,
                    true,
                )]),
            )
            .await
            .expect("the store answers");
        module
            .session_closed(&Stub { unaccounted: true }, session_id)
            .await;
        let items = module
            .store()
            .expect("the store")
            .inbox(&owner(), &Viewer::Owner, true)
            .expect("the inbox");
        let approval = items
            .iter()
            .find(|item| item.rule == kr_protocol::attention::AttentionRule::PendingApproval)
            .expect("the approval stays");
        assert!(approval.uncertain);
    }

    /// A page that arrives after its session's closure is not taken: the closure holds the store
    /// while it takes the link away, and the page is taken only from the link that speaks for the
    /// session then. A page from a link that still does is taken.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_that_arrives_after_its_session_closed_is_not_taken() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let closed = SessionId::new(kr_ipc::new_uuid());
        let open = SessionId::new(kr_ipc::new_uuid());
        let (closed_link, _closed_reader, _closed_writer) = linked(&temp, 1, &module, closed).await;
        let (open_link, _open_reader, _open_writer) = linked(&temp, 2, &module, open).await;

        module
            .session_closed(&Stub { unaccounted: true }, closed)
            .await;
        let late = module
            .take_page(
                closed,
                &closed_link,
                Cursors::default(),
                &question_page(closed),
            )
            .await
            .expect("the store answers");
        assert!(matches!(late, Taken::Stale));
        let current = module
            .take_page(open, &open_link, Cursors::default(), &question_page(open))
            .await
            .expect("the store answers");
        assert!(matches!(current, Taken::Complete));

        let items = module
            .store()
            .expect("the store")
            .inbox(&owner(), &Viewer::Owner, true)
            .expect("the inbox");
        assert_eq!(items.len(), 1, "{items:?}");
        assert_eq!(items[0].session_id, Nullable::some(open));
        assert!(!module.origins().certified.contains_key(&closed));
    }

    /// Text a worker answered is served only if its session still stands when every owner has
    /// answered: a session closed over a worker this host could not account for while the read
    /// waited for another session serves none of it, and a session that stands serves its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn text_answered_before_an_unaccounted_closure_is_not_served_after_it() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let closing = SessionId::new(kr_ipc::new_uuid());
        let slow = SessionId::new(kr_ipc::new_uuid());
        let standing = SessionId::new(kr_ipc::new_uuid());
        let mut ends = BTreeMap::new();
        for (display, session_id) in [(1, closing), (2, slow), (3, standing)] {
            let (link, reader, writer) = linked(&temp, display, &module, session_id).await;
            module
                .take_page(
                    session_id,
                    &link,
                    Cursors::default(),
                    &question_page(session_id),
                )
                .await
                .expect("the page is taken");
            ends.insert(session_id, (reader, writer));
        }

        let reading = {
            let module = Arc::clone(&module);
            tokio::spawn(async move {
                module
                    .read(
                        &Stub { unaccounted: true },
                        &Caller::Owner,
                        &owner(),
                        &inbox_request(),
                    )
                    .await
            })
        };
        // The two workers that answer do so at once; the slow one never does, so the read waits
        // for it until its bound.
        for session_id in [closing, standing] {
            let (reader, writer) = ends.get_mut(&session_id).expect("its end");
            let ControlFrame::AttentionText(request) = reader
                .read_message::<ControlFrame>()
                .await
                .expect("the text is asked for")
            else {
                panic!("a text request");
            };
            writer
                .write_message(&ControlFrame::AttentionTextAnswer(Box::new(
                    AttentionTextAnswer {
                        request_id: request.request_id,
                        privacy_generation: Nullable::some(U64::ZERO),
                        release_until_boot_ms: lease_from_now(),
                        texts: request
                            .records
                            .iter()
                            .map(|record| AttentionRecordText {
                                source: record.source,
                                sequence: record.sequence,
                                text: Nullable::some(format!("asked in {session_id}")),
                            })
                            .collect(),
                    },
                )))
                .await
                .expect("answers");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        module
            .session_closed(&Stub { unaccounted: true }, closing)
            .await;

        let started = Instant::now();
        let read: AttentionReadResult = reading
            .await
            .expect("the read finishes")
            .expect("the inbox reads")
            .to_typed()
            .expect("decodes");
        assert!(started.elapsed() < TEXT_WAIT + Duration::from_secs(5));
        let summary = |session_id: SessionId| {
            read.items
                .iter()
                .find(|item| item.session_id == Nullable::some(session_id))
                .expect("the item")
                .summary
                .0
                .clone()
        };
        assert_eq!(
            summary(closing),
            None,
            "its closure came before the text was served"
        );
        assert_eq!(summary(slow), None, "it never answered");
        assert_eq!(summary(standing), Some(format!("asked in {standing}")));
    }

    /// More records than one text request carries are asked for in requests that each carry no
    /// more, and every record is answered where it stood.
    #[tokio::test(flavor = "multi_thread")]
    async fn more_records_than_one_text_request_carries_are_asked_for_in_batches() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (_link, mut reader, mut writer) = linked(&temp, 1, &module, session_id).await;
        let records: Vec<(usize, EventCursor)> = (0..300_u64)
            .map(|sequence| {
                (
                    usize::try_from(sequence).expect("small"),
                    EventCursor::in_session(session_id, AttentionSource::HostEvents, sequence + 1),
                )
            })
            .collect();
        let asking = {
            let module = Arc::clone(&module);
            tokio::spawn(async move {
                module
                    .texts(&Stub { unaccounted: false }, &records, &BTreeSet::new())
                    .await
            })
        };
        let mut sizes = Vec::new();
        for _ in 0..2 {
            let ControlFrame::AttentionText(request) = reader
                .read_message::<ControlFrame>()
                .await
                .expect("the text is asked for")
            else {
                panic!("a text request");
            };
            sizes.push(request.records.len());
            writer
                .write_message(&ControlFrame::AttentionTextAnswer(Box::new(
                    AttentionTextAnswer {
                        request_id: request.request_id,
                        privacy_generation: Nullable::some(U64::ZERO),
                        release_until_boot_ms: lease_from_now(),
                        texts: request
                            .records
                            .iter()
                            .map(|record| AttentionRecordText {
                                source: record.source,
                                sequence: record.sequence,
                                text: Nullable::some(format!("record {}", record.sequence.get())),
                            })
                            .collect(),
                    },
                )))
                .await
                .expect("answers");
        }
        sizes.sort_unstable();
        assert_eq!(sizes, vec![44, 256]);
        let Texts {
            mut served, ticket, ..
        } = asking.await.expect("the texts are read");
        assert_eq!(
            ticket.entries.len(),
            2,
            "each answer that carried text is on the ticket"
        );
        served.sort_by_key(|(index, _)| *index);
        assert_eq!(served.len(), 300);
        for (index, text) in served {
            assert_eq!(text, Some(format!("record {}", index + 1)));
        }
    }

    /// A worker's statement of its privacy fence.
    fn statement(sequence: u64, raised: bool, generation: Option<u64>) -> ControlFrame {
        ControlFrame::AttentionBarrier(AttentionBarrier {
            request_id: RequestId::new(sequence),
            sequence: U64::new(sequence),
            raised,
            generation: Nullable(generation.map(U64::new)),
        })
    }

    /// What the daemon knows of a session's fence now.
    async fn fence_of(module: &AttentionModule, session_id: SessionId) -> SessionFence {
        module
            .release
            .read()
            .await
            .get(&session_id)
            .copied()
            .unwrap_or_default()
    }

    /// Sets what the daemon knows of a session's fence, as statements and answers would.
    async fn set_fence(module: &AttentionModule, session_id: SessionId, fence: SessionFence) {
        module.release.write().await.insert(session_id, fence);
    }

    /// A ticket for text answered in each session under `generation`, released until `until`.
    fn ticket(sessions: &[SessionId], generation: u64, until: u64) -> Ticket {
        Ticket {
            entries: sessions
                .iter()
                .map(|session_id| TicketEntry {
                    session_id: *session_id,
                    generation: Some(generation),
                    release_until: until,
                })
                .collect(),
            generated: Vec::new(),
        }
    }

    /// An answer carrying `bytes` bytes of text: more than a peer that stops reading takes whole.
    fn answer_of(bytes: usize) -> ControlFrame {
        frame(
            RequestId::new(7),
            Ok(ParamsValue::from_typed(&"t".repeat(bytes)).expect("encodes")),
        )
    }

    /// The same answer with its text withheld.
    fn withheld() -> ControlFrame {
        frame(
            RequestId::new(7),
            Ok(ParamsValue::from_typed(&String::new()).expect("encodes")),
        )
    }

    /// An owner's connection for the test to write an answer on, and its far end, which reads
    /// nothing until the test does.
    pub(crate) async fn owner_connection(
        temp: &kr_ipc::testing::TempHost,
        display: u64,
    ) -> (FrameWriter, FrameReader) {
        let (writer, far) = owner_connection_raw(temp, display).await;
        let (reader, _) = kr_ipc::framed::split(far, StreamKind::Control);
        (writer, reader)
    }

    /// As [`owner_connection`], with the far end as the connection itself, so that a test can read
    /// bytes of a frame before the frame is whole.
    async fn owner_connection_raw(
        temp: &kr_ipc::testing::TempHost,
        display: u64,
    ) -> (FrameWriter, kr_ipc::endpoint::Connection) {
        let endpoint = temp
            .environment()
            .worker_endpoint(DisplayNumber::new(display))
            .expect("an endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds");
        let accepting = tokio::spawn(async move { listener.accept().await.expect("accepts").0 });
        let near = kr_ipc::endpoint::Connection::connect(&endpoint)
            .await
            .expect("connects");
        let far = accepting.await.expect("accepted");
        let (_, writer) = kr_ipc::framed::split(near, StreamKind::Control);
        (writer, far)
    }

    /// How long a test waits for what the writer of an answer does before it calls that a failure.
    /// Nothing is decided by it: the waits are on conditions.
    const WRITER_LIVENESS: Duration = Duration::from_secs(60);

    /// Waits until a byte of the frame being written has reached the far end of its connection,
    /// which is when the writer has put part of it there, and takes that byte.
    ///
    /// One byte shows that the writer has started and can no longer withdraw the frame. That it is
    /// then waiting for the reader rests on the answers these cases write being larger than what a
    /// connection takes whole at its default buffer sizes, which the cases do not set: each checks
    /// at the end, by the bytes that came, that the reader never held the whole answer.
    async fn until_part_of_it_has_gone(far: &mut kr_ipc::endpoint::Connection) {
        use tokio::io::AsyncReadExt as _;
        let mut byte = [0_u8; 1];
        tokio::time::timeout(WRITER_LIVENESS, far.read_exact(&mut byte))
            .await
            .expect("part of the answer reaches the reader")
            .expect("part of the answer reaches the reader");
    }

    /// Reads the far end of a connection to its end, and says how many bytes came.
    async fn read_to_the_end(mut far: kr_ipc::endpoint::Connection) -> usize {
        use tokio::io::AsyncReadExt as _;
        let mut rest = Vec::new();
        tokio::time::timeout(WRITER_LIVENESS, far.read_to_end(&mut rest))
            .await
            .expect("the connection ends")
            .expect("the rest is read");
        rest.len()
    }

    /// How many bytes the answer the cases below write is, framed.
    fn whole_answer_bytes() -> usize {
        FrameWriter::encode(StreamKind::Control, &answer_of(900 * 1024))
            .expect("encodes")
            .len()
    }

    /// KR-REQ-24.11: a statement is applied only from the link that speaks for its session and
    /// only after the last one applied from that link, and is acknowledged once applied; a page
    /// records its generation but lowers no barrier.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_statement_is_applied_only_from_the_session_s_link_and_after_the_last() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (_link, mut reader, mut writer) = linked(&temp, 1, &module, session_id).await;

        writer
            .write_message(&statement(5, true, Some(0)))
            .await
            .expect("states");
        let ControlFrame::AttentionBarrierAcknowledged(acknowledged) = reader
            .read_message::<ControlFrame>()
            .await
            .expect("acknowledged")
        else {
            panic!("an acknowledgement");
        };
        assert_eq!(acknowledged.sequence, U64::new(5));
        let fence = fence_of(&module, session_id).await;
        assert!(fence.barrier);
        assert_eq!(fence.recorded, Some(0));

        // An earlier statement that arrives late is neither applied nor acknowledged.
        writer
            .write_message(&statement(4, false, Some(0)))
            .await
            .expect("states");
        assert!(
            tokio::time::timeout(
                Duration::from_millis(300),
                reader.read_message::<ControlFrame>()
            )
            .await
            .is_err()
        );
        assert!(fence_of(&module, session_id).await.barrier);

        // A page records a later generation and lowers nothing.
        writer
            .write_message(&ControlFrame::AttentionSourcePage(Box::new(
                AttentionSourcePage {
                    privacy_generation: Nullable::some(U64::new(1)),
                    ..question_page(session_id)
                },
            )))
            .await
            .expect("pages");
        tokio::time::sleep(Duration::from_millis(200)).await;
        let fence = fence_of(&module, session_id).await;
        assert_eq!(fence.recorded, Some(1));
        assert!(fence.barrier, "only a statement lowers a barrier");

        // A link that no longer speaks for the session is not listened to; the one that does
        // starts an order of its own.
        let (_newer, mut newer_reader, mut newer_writer) =
            linked(&temp, 2, &module, session_id).await;
        writer
            .write_message(&statement(9, false, Some(1)))
            .await
            .expect("states");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(fence_of(&module, session_id).await.barrier);
        newer_writer
            .write_message(&statement(1, false, Some(1)))
            .await
            .expect("states");
        let ControlFrame::AttentionBarrierAcknowledged(acknowledged) = newer_reader
            .read_message::<ControlFrame>()
            .await
            .expect("acknowledged")
        else {
            panic!("an acknowledgement");
        };
        assert_eq!(acknowledged.sequence, U64::new(1));
        let fence = fence_of(&module, session_id).await;
        assert!(!fence.barrier);
        assert_eq!(fence.recorded, Some(1));
    }

    /// KR-REQ-24.11: a statement that cannot name the session's generation lowers no barrier and
    /// moves no recorded generation, whatever it says about a transition.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_statement_that_names_no_generation_lowers_no_barrier() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (_link, mut reader, mut writer) = linked(&temp, 1, &module, session_id).await;
        for (sequence, raised, generation) in [(1, true, Some(0)), (2, false, None)] {
            writer
                .write_message(&statement(sequence, raised, generation))
                .await
                .expect("states");
            let _ = reader
                .read_message::<ControlFrame>()
                .await
                .expect("acknowledged");
        }
        let fence = fence_of(&module, session_id).await;
        assert!(fence.barrier, "the barrier stands");
        assert_eq!(fence.recorded, Some(0));
    }

    /// KR-REQ-24.11: a session closed over a worker the host could not account for releases
    /// nothing more of what its worker answered: not an answer already put together for a reader,
    /// not the rest of one part way to its reader, and not a delivery's text. A closure the host
    /// could account for leaves the answers its worker gave releasable.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_unaccounted_closure_stops_what_its_worker_answered() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let closing = SessionId::new(kr_ipc::new_uuid());
        let (link, mut reader, mut writer) = linked(&temp, 1, &module, closing).await;
        module
            .take_page(closing, &link, Cursors::default(), &question_page(closing))
            .await
            .expect("the page is taken");
        let assembling = {
            let module = Arc::clone(&module);
            tokio::spawn(async move {
                module
                    .read_released(
                        &Stub { unaccounted: true },
                        &Caller::Owner,
                        &owner(),
                        &inbox_request(),
                    )
                    .await
            })
        };
        let ControlFrame::AttentionText(request) =
            reader.read_message::<ControlFrame>().await.expect("asked")
        else {
            panic!("a text request");
        };
        writer
            .write_message(&ControlFrame::AttentionTextAnswer(Box::new(
                AttentionTextAnswer {
                    request_id: request.request_id,
                    privacy_generation: Nullable::some(U64::ZERO),
                    release_until_boot_ms: lease_from_now(),
                    texts: request
                        .records
                        .iter()
                        .map(|record| AttentionRecordText {
                            source: record.source,
                            sequence: record.sequence,
                            text: Nullable::some("which branch?".to_owned()),
                        })
                        .collect(),
                },
            )))
            .await
            .expect("answers");
        let assembled = assembling.await.expect("the read finishes");
        assert!(!assembled.ticket.is_empty(), "the answer carries live text");

        // A delivery's ticket and an answer part way to its reader, from the same session, with
        // leases that cannot lapse by themselves.
        let delivery = ticket(&[closing], 0, u64::MAX);
        assert_eq!(module.release_delivery(&delivery, || 1).await, Some(1));
        let (mut partway, mut partway_far) = owner_connection_raw(&temp, 2).await;
        let writing = {
            let module = Arc::clone(&module);
            let ticket = ticket(&[closing], 0, u64::MAX);
            tokio::spawn(async move {
                let written = module
                    .write_released_held(
                        &mut partway,
                        StreamKind::Control,
                        Released {
                            frame: answer_of(900 * 1024),
                            withheld: Some(withheld()),
                            ticket,
                        },
                        None,
                    )
                    .await;
                drop(partway);
                written
            })
        };
        until_part_of_it_has_gone(&mut partway_far).await;
        assert!(!writing.is_finished());

        module
            .session_closed(&Stub { unaccounted: true }, closing)
            .await;
        let draining = tokio::spawn(read_to_the_end(partway_far));
        assert!(
            tokio::time::timeout(WRITER_LIVENESS, writing)
                .await
                .expect("the write stops")
                .expect("the write finishes")
                .is_err(),
            "the rest of the answer does not go"
        );
        let received = 1 + draining.await.expect("the read finishes");
        assert!(
            received < whole_answer_bytes(),
            "the reader never holds the whole answer: {received} bytes came"
        );
        assert_eq!(module.release_delivery(&delivery, || 1).await, None);
        let (mut whole, mut whole_reader) = owner_connection(&temp, 3).await;
        module
            .write_released_held(&mut whole, StreamKind::Control, assembled, None)
            .await
            .expect("the withheld answer is written");
        let read = whole_reader
            .read_message::<ControlFrame>()
            .await
            .expect("the reader gets an answer");
        let ControlFrame::Response(response) = read else {
            panic!("a response");
        };
        let Outcome::Ok(value) = response.outcome else {
            panic!("the read was refused");
        };
        let inbox: AttentionReadResult = value.to_typed().expect("decodes");
        assert!(inbox.items.iter().all(|item| !item.summary.is_present()));

        // A closure the host could account for keeps what the worker answered releasable.
        let handed_over = SessionId::new(kr_ipc::new_uuid());
        set_fence(
            &module,
            handed_over,
            SessionFence {
                recorded: Some(0),
                ..SessionFence::default()
            },
        )
        .await;
        let kept = ticket(&[handed_over], 0, lease_from_now().get());
        module
            .session_closed(&Stub { unaccounted: false }, handed_over)
            .await;
        assert_eq!(module.release_delivery(&kept, || 1).await, Some(1));
    }

    /// KR-REQ-24.11: an owner's answer partly written when the barrier rises is not finished: the
    /// next transport write is refused, and the caller ends the connection, so the reader never
    /// holds the whole answer.
    ///
    /// The barrier rises once part of the answer has reached the reader, and the lease of the text
    /// is one that cannot lapse by itself, so how late the writer starts decides nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_owner_answer_partly_written_when_the_barrier_rises_is_cut() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        set_fence(
            &module,
            session_id,
            SessionFence {
                recorded: Some(0),
                ..SessionFence::default()
            },
        )
        .await;
        let (mut writer, mut far) = owner_connection_raw(&temp, 1).await;
        let released = Released {
            frame: answer_of(900 * 1024),
            withheld: Some(withheld()),
            ticket: ticket(&[session_id], 0, u64::MAX),
        };
        let writing = {
            let module = Arc::clone(&module);
            tokio::spawn(async move {
                let written = module
                    .write_released_held(&mut writer, StreamKind::Control, released, None)
                    .await;
                drop(writer);
                written
            })
        };
        until_part_of_it_has_gone(&mut far).await;
        assert!(!writing.is_finished(), "the reader has taken part of it");

        fence_raised(&module, session_id).await;
        let reading = tokio::spawn(read_to_the_end(far));
        let written = tokio::time::timeout(WRITER_LIVENESS, writing)
            .await
            .expect("the write stops")
            .expect("the write finishes");
        assert!(written.is_err(), "the answer is not finished");
        let received = 1 + tokio::time::timeout(WRITER_LIVENESS, reading)
            .await
            .expect("the connection ends")
            .expect("the read finishes");
        assert!(
            received < whole_answer_bytes(),
            "the reader never holds the whole answer: {received} bytes came"
        );
    }

    async fn fence_raised(module: &AttentionModule, session_id: SessionId) {
        module
            .release
            .write()
            .await
            .entry(session_id)
            .or_default()
            .barrier = true;
    }

    /// KR-REQ-24.11: an answer none of which has gone when its ticket stops holding is taken back,
    /// and the same answer with its text withheld goes instead; a read with text from two
    /// sessions is stopped by a transition in either.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_none_of_which_went_is_answered_without_its_text() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let quiet = SessionId::new(kr_ipc::new_uuid());
        let moving = SessionId::new(kr_ipc::new_uuid());
        for session_id in [quiet, moving] {
            set_fence(
                &module,
                session_id,
                SessionFence {
                    recorded: Some(0),
                    ..SessionFence::default()
                },
            )
            .await;
        }
        fence_raised(&module, moving).await;
        let (mut writer, mut reader) = owner_connection(&temp, 1).await;
        module
            .write_released_held(
                &mut writer,
                StreamKind::Control,
                Released {
                    frame: answer_of(64),
                    withheld: Some(withheld()),
                    ticket: ticket(&[quiet, moving], 0, lease_from_now().get()),
                },
                None,
            )
            .await
            .expect("the withheld answer is written");
        let read = reader
            .read_message::<ControlFrame>()
            .await
            .expect("the reader gets an answer");
        assert_eq!(read, withheld());
    }

    /// KR-REQ-24.11: a lease that ends between two transport writes of one answer stops the
    /// second, and the answer is not finished.
    ///
    /// The lease is held to a clock the case moves, and moves once part of the answer has reached
    /// the reader, so how late the writer starts decides nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_lease_that_ends_part_way_through_an_answer_stops_it() {
        let temp = kr_ipc::testing::TempHost::create();
        let clock = kr_ipc::clock::ManualSharedClock::new();
        let module = module_held_to(&temp, &clock);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        set_fence(
            &module,
            session_id,
            SessionFence {
                recorded: Some(0),
                ..SessionFence::default()
            },
        )
        .await;
        let (mut writer, mut far) = owner_connection_raw(&temp, 1).await;
        let until = clock.boot_elapsed_ms() + RELEASE_MARGIN_MS + 400;
        let writing = {
            let module = Arc::clone(&module);
            tokio::spawn(async move {
                let written = module
                    .write_released_held(
                        &mut writer,
                        StreamKind::Control,
                        Released {
                            frame: answer_of(900 * 1024),
                            withheld: Some(withheld()),
                            ticket: ticket(&[session_id], 0, until),
                        },
                        None,
                    )
                    .await;
                drop(writer);
                written
            })
        };
        until_part_of_it_has_gone(&mut far).await;
        // The lease still holds, and the connection takes no more than it has room for, so the
        // writer is waiting for the reader with the answer unfinished.
        assert!(!writing.is_finished());
        clock.advance(Duration::from_millis(400 + 1));
        let reading = tokio::spawn(read_to_the_end(far));
        let written = tokio::time::timeout(WRITER_LIVENESS, writing)
            .await
            .expect("the write stops")
            .expect("the write finishes");
        // The refusal the write makes once part of the answer has gone and the lease no longer
        // holds, and not a failure of the connection or of the encoding before anything was sent.
        assert!(
            matches!(
                written,
                Err(kr_ipc::IpcError::Socket {
                    operation: "write",
                    ..
                })
            ),
            "the answer was not finished: {written:?}"
        );
        let received = 1 + tokio::time::timeout(WRITER_LIVENESS, reading)
            .await
            .expect("the connection ends")
            .expect("the read finishes");
        assert!(
            received < whole_answer_bytes(),
            "the reader never holds the whole answer: {received} bytes came"
        );
    }

    /// KR-REQ-24.11: the lease that an answer is held to is asked before the ticket's clock is
    /// compared, so that no wait for the lease's policy lock stands after the comparison. The
    /// lease's question here waits, as that lock does, until the ticket's time has passed: the
    /// answer with its text is not written, and the reader gets the answer with its text withheld.
    /// The control: where the clock stands still in the wait, the answer is written whole.
    ///
    /// The lease is held to a clock the case moves, and the wait ends when the case lets it, so
    /// how late the writer starts decides nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_ticket_is_compared_with_the_clock_after_the_lease_is_asked() {
        for passes in [false, true] {
            let temp = kr_ipc::testing::TempHost::create();
            let clock = kr_ipc::clock::ManualSharedClock::new();
            let module = module_held_to(&temp, &clock);
            let session_id = SessionId::new(kr_ipc::new_uuid());
            set_fence(
                &module,
                session_id,
                SessionFence {
                    recorded: Some(0),
                    ..SessionFence::default()
                },
            )
            .await;
            let (mut writer, mut reader) = owner_connection(&temp, 1).await;
            let until = clock.boot_elapsed_ms() + RELEASE_MARGIN_MS + 400;
            let (arrived, reached) = std::sync::mpsc::channel::<()>();
            let (let_go, waiting) = std::sync::mpsc::channel::<()>();
            let writing = {
                let module = Arc::clone(&module);
                tokio::spawn(async move {
                    // The lease's question waits once, where the first write is asked.
                    let waiting = std::sync::Mutex::new(waiting);
                    let asked = std::sync::atomic::AtomicBool::new(false);
                    let refused = |_: &mut LeaseAsked| {
                        if !asked.swap(true, Ordering::SeqCst) {
                            arrived
                                .send(())
                                .expect("the case waits for the lease's question");
                            waiting
                                .lock()
                                .expect("the wait is free")
                                .recv_timeout(WRITER_LIVENESS)
                                .expect("the case lets the lease's question go");
                        }
                        None
                    };
                    let written = module
                        .write_released_held(
                            &mut writer,
                            StreamKind::Control,
                            Released {
                                frame: answer_of(64),
                                withheld: Some(withheld()),
                                ticket: ticket(&[session_id], 0, until),
                            },
                            Some(&LeaseHold { refused: &refused }),
                        )
                        .await;
                    drop(writer);
                    written
                })
            };
            tokio::task::spawn_blocking(move || reached.recv_timeout(WRITER_LIVENESS))
                .await
                .expect("the wait ends")
                .expect("the writer asks the lease");
            if !passes {
                // The ticket's time passes while the lease's question waits.
                clock.advance(Duration::from_millis(400 + 1));
            }
            let_go.send(()).expect("the lease's question goes on");
            tokio::time::timeout(WRITER_LIVENESS, writing)
                .await
                .expect("the write ends")
                .expect("the write finishes")
                .expect("an answer is written");
            let read = reader
                .read_message::<ControlFrame>()
                .await
                .expect("the reader gets an answer");
            assert_eq!(
                read,
                if passes { answer_of(64) } else { withheld() },
                "the clock moved past the ticket in the lease's wait: {}",
                !passes
            );
        }
    }

    /// KR-REQ-24.11: a statement is applied while other sessions release text without pause: the
    /// release lock is fair, so an exclusive request stops new releases and waits only for the
    /// ones admitted before it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_statement_is_applied_while_other_sessions_release_without_pause() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (_link, mut reader, mut writer) = linked(&temp, 1, &module, session_id).await;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut releasing = Vec::new();
        let mut released = Vec::new();
        for _ in 0..3 {
            let module = Arc::clone(&module);
            let stop = Arc::clone(&stop);
            let once = Arc::new(std::sync::atomic::AtomicBool::new(false));
            released.push(Arc::clone(&once));
            releasing.push(tokio::spawn(async move {
                while !stop.load(Ordering::SeqCst) {
                    let fences = module.release.read().await;
                    // One transport write's worth of holding it.
                    std::thread::sleep(Duration::from_millis(2));
                    drop(fences);
                    once.store(true, Ordering::SeqCst);
                    tokio::task::yield_now().await;
                }
            }));
        }
        // The statement is stated beside releases that are under way: every task has released once.
        tokio::time::timeout(WRITER_LIVENESS, async {
            while !released.iter().all(|once| once.load(Ordering::SeqCst)) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the release loops are under way");
        writer
            .write_message(&statement(1, true, Some(0)))
            .await
            .expect("states");
        // Acknowledged while the releases go on: they are stopped only after it, so an exclusive
        // request that waited for the releasers to stop would never be answered, and the bound
        // only ends a request that never is.
        let acknowledged =
            tokio::time::timeout(WRITER_LIVENESS, reader.read_message::<ControlFrame>())
                .await
                .expect("the statement is applied while other sessions release")
                .expect("acknowledged");
        assert!(matches!(
            acknowledged,
            ControlFrame::AttentionBarrierAcknowledged(_)
        ));
        stop.store(true, Ordering::SeqCst);
        for task in releasing {
            task.await.expect("the release loop ends");
        }
    }

    /// KR-REQ-24.11: a delivery send is released one transport write at a time, and only while
    /// its text's ticket holds: not once the lease has ended, not while a transition is raised,
    /// and not once a later generation is recorded.
    ///
    /// The lease is held to a clock the case moves, and the tickets that must hold cannot lapse
    /// by themselves, so how long the case takes between its steps decides nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_delivery_send_is_released_only_while_its_ticket_holds() {
        let temp = kr_ipc::testing::TempHost::create();
        let clock = kr_ipc::clock::ManualSharedClock::new();
        let module = module_held_to(&temp, &clock);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        set_fence(
            &module,
            session_id,
            SessionFence {
                recorded: Some(0),
                ..SessionFence::default()
            },
        )
        .await;
        let short = ticket(
            &[session_id],
            0,
            clock.boot_elapsed_ms() + RELEASE_MARGIN_MS + 300,
        );
        assert_eq!(module.release_delivery(&short, || 1).await, Some(1));
        clock.advance(Duration::from_millis(300 + 1));
        assert_eq!(module.release_delivery(&short, || 1).await, None);

        let long = ticket(&[session_id], 0, u64::MAX);
        assert_eq!(module.release_delivery(&long, || 1).await, Some(1));
        fence_raised(&module, session_id).await;
        assert_eq!(module.release_delivery(&long, || 1).await, None);
        set_fence(
            &module,
            session_id,
            SessionFence {
                recorded: Some(1),
                ..SessionFence::default()
            },
        )
        .await;
        assert_eq!(module.release_delivery(&long, || 1).await, None);
    }

    /// KR-REQ-24.11: text a worker answered before it raised a transition is withheld when the
    /// read that holds it releases after the raise, and a read with text from two sessions is
    /// stopped by the transition in one of them.
    #[tokio::test(flavor = "multi_thread")]
    async fn text_answered_before_a_raise_is_withheld_after_it() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let raising = SessionId::new(kr_ipc::new_uuid());
        let other = SessionId::new(kr_ipc::new_uuid());
        let mut ends = BTreeMap::new();
        for (display, session_id) in [(1, raising), (2, other)] {
            let (link, reader, writer) = linked(&temp, display, &module, session_id).await;
            module
                .take_page(
                    session_id,
                    &link,
                    Cursors::default(),
                    &question_page(session_id),
                )
                .await
                .expect("the page is taken");
            ends.insert(session_id, (reader, writer));
        }
        let reading = {
            let module = Arc::clone(&module);
            tokio::spawn(async move {
                module
                    .read(
                        &Stub { unaccounted: false },
                        &Caller::Owner,
                        &owner(),
                        &inbox_request(),
                    )
                    .await
            })
        };
        let answer = |request: &AttentionTextRequest, session_id: SessionId| {
            ControlFrame::AttentionTextAnswer(Box::new(AttentionTextAnswer {
                request_id: request.request_id,
                privacy_generation: Nullable::some(U64::ZERO),
                release_until_boot_ms: lease_from_now(),
                texts: request
                    .records
                    .iter()
                    .map(|record| AttentionRecordText {
                        source: record.source,
                        sequence: record.sequence,
                        text: Nullable::some(format!("asked in {session_id}")),
                    })
                    .collect(),
            }))
        };
        // The raising session answers, then raises its transition before the other answers.
        {
            let (reader, writer) = ends.get_mut(&raising).expect("its end");
            let ControlFrame::AttentionText(request) =
                reader.read_message::<ControlFrame>().await.expect("asked")
            else {
                panic!("a text request");
            };
            writer
                .write_message(&answer(&request, raising))
                .await
                .expect("answers");
            writer
                .write_message(&statement(1, true, Some(0)))
                .await
                .expect("raises");
            let ControlFrame::AttentionBarrierAcknowledged(_) = reader
                .read_message::<ControlFrame>()
                .await
                .expect("acknowledged")
            else {
                panic!("an acknowledgement");
            };
        }
        {
            let (reader, writer) = ends.get_mut(&other).expect("its end");
            let ControlFrame::AttentionText(request) =
                reader.read_message::<ControlFrame>().await.expect("asked")
            else {
                panic!("a text request");
            };
            writer
                .write_message(&answer(&request, other))
                .await
                .expect("answers");
        }
        let read: AttentionReadResult = reading
            .await
            .expect("the read finishes")
            .expect("the inbox reads")
            .to_typed()
            .expect("decodes");
        assert_eq!(read.items.len(), 2);
        assert!(
            read.items.iter().all(|item| item.summary.0.is_none()),
            "the raise stops the whole answer: {:?}",
            read.items
        );
    }

    /// An answer the worker decided and sends on its way.
    fn text_answer(
        request: &AttentionTextRequest,
        generation: u64,
        release_until: u64,
    ) -> ControlFrame {
        ControlFrame::AttentionTextAnswer(Box::new(AttentionTextAnswer {
            request_id: request.request_id,
            privacy_generation: Nullable::some(U64::new(generation)),
            release_until_boot_ms: U64::new(release_until),
            texts: request
                .records
                .iter()
                .map(|record| AttentionRecordText {
                    source: record.source,
                    sequence: record.sequence,
                    text: Nullable::some("which branch?".to_owned()),
                })
                .collect(),
        }))
    }

    /// Reads the next text request the store sends a worker.
    async fn text_request(reader: &mut FrameReader) -> AttentionTextRequest {
        loop {
            match reader
                .read_message::<ControlFrame>()
                .await
                .expect("the store asks")
            {
                ControlFrame::AttentionText(request) => return request,
                ControlFrame::AttentionBarrierAcknowledged(_) => {}
                other => panic!("expected a text request, got {other:?}"),
            }
        }
    }

    /// KR-REQ-24.11: an answer that first reaches the daemon once its lease has ended, as one
    /// still on its way when the worker committed without an acknowledgement does, is withheld,
    /// though the daemon never heard of the transition and still records the answer's generation.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_answer_that_arrives_after_its_lease_is_withheld() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, mut reader, mut writer) = linked(&temp, 1, &module, session_id).await;
        module
            .take_page(
                session_id,
                &link,
                Cursors::default(),
                &question_page(session_id),
            )
            .await
            .expect("the page is taken");
        let reading = {
            let module = Arc::clone(&module);
            tokio::spawn(async move {
                module
                    .read_released(
                        &Stub { unaccounted: false },
                        &Caller::Owner,
                        &owner(),
                        &inbox_request(),
                    )
                    .await
            })
        };
        let request = text_request(&mut reader).await;
        // Decided now with a lease past the margin, and delivered only once that lease has ended:
        // a worker without an acknowledgement commits no earlier than that.
        let until = kr_ipc::clock::boot_elapsed_ms() + RELEASE_MARGIN_MS + 300;
        while kr_ipc::clock::boot_elapsed_ms() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        writer
            .write_message(&text_answer(&request, 0, until))
            .await
            .expect("answers");
        let released = reading.await.expect("the read finishes");
        // The answer reached the read in time: the response holds its text, bound by the
        // answer's own lease, and what withholds it is that lease, not a request left unanswered.
        let ControlFrame::Response(assembled) = &released.frame else {
            panic!("a response");
        };
        let Outcome::Ok(value) = &assembled.outcome else {
            panic!("the read was refused");
        };
        let assembled: AttentionReadResult = value.to_typed().expect("decodes");
        assert!(
            assembled.items.iter().any(|item| item.summary.is_present()),
            "the response was assembled with the answer's text"
        );
        assert!(released.withheld.is_some());
        assert!(!released.ticket.is_empty());
        assert!(
            released
                .ticket
                .entries
                .iter()
                .all(|entry| entry.release_until == until),
            "the ticket carries the answer's own lease"
        );
        let fence = fence_of(&module, session_id).await;
        assert!(!fence.barrier);
        assert_eq!(fence.recorded, Some(0));
        let (mut owner_writer, mut owner_reader) = owner_connection(&temp, 2).await;
        module
            .write_released_held(&mut owner_writer, StreamKind::Control, released, None)
            .await
            .expect("an answer is written");
        let ControlFrame::Response(response) = owner_reader
            .read_message::<ControlFrame>()
            .await
            .expect("the reader gets an answer")
        else {
            panic!("a response");
        };
        let Outcome::Ok(value) = response.outcome else {
            panic!("the read was refused");
        };
        let inbox: AttentionReadResult = value.to_typed().expect("decodes");
        assert!(inbox.items.iter().all(|item| !item.summary.is_present()));
    }

    /// KR-REQ-24.11: a raise the daemon learns only after the commit it announces holds back even
    /// text decided under the committed generation, until the statement that settles it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_raise_that_arrives_after_its_commit_stands_until_it_is_settled() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (_link, mut reader, mut writer) = linked(&temp, 1, &module, session_id).await;
        // The commit reaches the daemon first, on a page, and the raise after it.
        writer
            .write_message(&ControlFrame::AttentionSourcePage(Box::new(
                AttentionSourcePage {
                    privacy_generation: Nullable::some(U64::new(1)),
                    ..question_page(session_id)
                },
            )))
            .await
            .expect("pages");
        writer
            .write_message(&statement(1, true, Some(0)))
            .await
            .expect("raises");
        let ControlFrame::AttentionBarrierAcknowledged(_) = reader
            .read_message::<ControlFrame>()
            .await
            .expect("acknowledged")
        else {
            panic!("an acknowledgement");
        };
        let current = ticket(&[session_id], 1, lease_from_now().get());
        let fence = fence_of(&module, session_id).await;
        assert_eq!(fence.recorded, Some(1));
        assert!(fence.barrier);
        assert_eq!(module.release_delivery(&current, || 1).await, None);
        writer
            .write_message(&statement(2, false, Some(1)))
            .await
            .expect("settles");
        let ControlFrame::AttentionBarrierAcknowledged(_) = reader
            .read_message::<ControlFrame>()
            .await
            .expect("acknowledged")
        else {
            panic!("an acknowledgement");
        };
        assert_eq!(module.release_delivery(&current, || 1).await, Some(1));
    }

    /// A timer that has fallen due for a session whose pages have not certified that moment is not
    /// a deadline the maintenance loop wakes for, and it is one once a certificate reaches it.
    #[tokio::test]
    async fn an_overdue_timer_without_a_certificate_is_not_a_deadline_to_wake_for() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        module
            .observe(&[SourceEvent::new(
                EventCursor::in_session(session_id, AttentionSource::Receipts, 1),
                kr_protocol::scalars::TimestampMs::new(kr_ipc::now_ms().get()),
                EventKind::ApprovalRequested {
                    request_id: kr_protocol::ids::ApprovalRequestId::new("req-1")
                        .expect("an identifier"),
                    session_id,
                    summary: String::new(),
                },
            )])
            .expect("the store records the approval");
        let later = module.reading().advanced(10 * 60_000);
        let due = module
            .store()
            .expect("the store")
            .next_deadline_of(&Origin::Session(session_id), later)
            .expect("the store answers")
            .expect("the reminder is due");
        assert!(due <= later.continuous_ms, "the reminder is overdue then");
        assert_eq!(
            module.next_decidable_deadline(later),
            None,
            "nothing certifies the moment it fell due"
        );
        module.origins().certified.insert(session_id, due);
        assert_eq!(module.next_decidable_deadline(later), Some(due));
    }

    /// A reach that connects to nothing, reads no journal, and counts how often it is asked about
    /// a closure.
    #[derive(Default)]
    struct Counting {
        asked: AtomicU64,
    }

    impl Reach for Counting {
        fn connect<'a>(
            &'a self,
            _worker: &'a KnownWorker,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>
        {
            Box::pin(async { Err(ControllerError::supervision("this test connects nothing")) })
        }

        fn unaccounted<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { false })
        }

        fn cleanup_owed<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn closed_journal(&self, _session_id: SessionId) -> ClosedJournal {
            ClosedJournal::Unreadable
        }

        fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
            None
        }
    }

    /// A worker for `session_id` as the directory knows it, published at `published_at_ms`.
    fn known(
        temp: &kr_ipc::testing::TempHost,
        session_id: SessionId,
        published_at_ms: u64,
    ) -> KnownWorker {
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
        let identity = kr_ipc::verify::WorkerIdentity::generate(
            session_id,
            kr_protocol::ids::SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            kr_protocol::hello::PROTOCOL_VERSION,
        )
        .expect("a session key");
        let endpoint = temp
            .environment()
            .worker_endpoint(DisplayNumber::new(5))
            .expect("an endpoint");
        KnownWorker {
            level: kr_protocol::retained::Level::this(),
            release: None,
            gateway_peer_check: None,
            descriptor: kr_protocol::worker::WorkerDescriptor {
                session_id,
                session_epoch: kr_protocol::ids::SessionEpoch::V1,
                environment_id: temp.environment_id(),
                display_number: DisplayNumber::new(5),
                boot_identity: boot,
                process_start_identity: process,
                protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
                endpoint: endpoint.as_text(),
                worker_public_key: *identity.public_key(),
                worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
                published_at_ms: TimestampMs::new(published_at_ms),
            },
            endpoint,
        }
    }

    /// A closed session the store cannot finish is tried again on the retry's own schedule: a
    /// retry that fails again does not wake the loop that made it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_closure_the_store_cannot_finish_is_retried_on_its_own_schedule() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        // From here on the store answers nothing, as a store that cannot be written does.
        let poisoning = Arc::clone(&module);
        let _ = std::thread::spawn(move || {
            let _held = poisoning.store.lock();
            panic!("the store stops answering");
        })
        .join();
        let reach = Arc::new(Counting::default());
        module.session_closed(reach.as_ref(), session_id).await;
        assert!(module.origins().unfinished.contains(&session_id));
        let first = reach.asked.load(Ordering::SeqCst);
        module.maintain(Arc::clone(&reach) as Arc<dyn Reach>);
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let retried = reach.asked.load(Ordering::SeqCst) - first;
        assert!(retried >= 1, "the loop tries the closure again");
        assert!(
            retried <= 2,
            "retried {retried} times in a second and a half rather than after its pause"
        );
    }

    /// A replacement of a session's worker waits for a page being taken from the link it replaces,
    /// and no certificate of the old worker's outlives it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_replacement_waits_for_a_page_being_taken_and_leaves_no_certificate() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
        {
            let mut origins = module.origins();
            origins.watched.insert(session_id);
            origins.workers.insert(
                session_id,
                Watched {
                    worker: known(&temp, session_id, 1),
                    revision: 0,
                    replaced: Arc::new(tokio::sync::Notify::new()),
                },
            );
        }
        // A page being taken holds the store from its look at the link to its certificate.
        let taking = module.store.lock().expect("the store");
        let replacing = {
            let module = Arc::clone(&module);
            let worker = known(&temp, session_id, 2);
            std::thread::spawn(move || {
                module.watch(Arc::new(Stub { unaccounted: false }), worker);
            })
        };
        std::thread::sleep(Duration::from_millis(200));
        module
            .origins()
            .certified
            .insert(session_id, kr_ipc::clock::boot_elapsed_ms());
        drop(taking);
        replacing.join().expect("the replacement finishes");
        let origins = module.origins();
        assert!(
            !origins.certified.contains_key(&session_id),
            "no certificate of the old worker's outlives the replacement"
        );
        assert!(
            !origins
                .links
                .get(&session_id)
                .is_some_and(|current| Arc::ptr_eq(current, &link))
        );
    }

    /// What the platform's time service says, as a test states it.
    fn platform_reading(qualified: bool) -> kr_protocol::action::TimeAdapterReading {
        use kr_worker::action::adapter::{UnixTimex, classify_unix, unix_model};
        let (time_state, status, maxerror_us) = if qualified {
            (unix_model::TIME_OK, unix_model::STA_PLL, 62_192)
        } else {
            (
                unix_model::TIME_ERROR,
                unix_model::STA_PLL | unix_model::STA_UNSYNC,
                16_000_000,
            )
        };
        classify_unix(
            "macos",
            "ntp_adjtime(2)",
            UnixTimex {
                time_state,
                status,
                maxerror_us,
                esterror_us: 500_000,
            },
            TimestampMs::new(CLOCK_START),
        )
    }

    /// The platform's time service, as a test states it.
    fn platform(qualified: bool) -> kr_worker::action::adapter::RecordedTimeAdapter {
        kr_worker::action::adapter::RecordedTimeAdapter::new(platform_reading(qualified))
    }

    /// Where the test host's wall clock starts.
    const CLOCK_START: u64 = 1_700_000_000_000;

    /// The host's one decision about its wall clock, over a real device store and a wall clock the
    /// test moves by hand. The floor's own record is the daemon's, and is tested with it.
    struct TestClock {
        trust: crate::service::net::clock_trust::ClockTrust,
        devices: crate::service::net::devices::DeviceDirectory,
        wall: Arc<AtomicU64>,
        /// Whether the host refuses every forgetting, as it does on a clock whose continuity is
        /// lost or whose floor is owed its record.
        refuses_forgetting: AtomicBool,
    }

    impl TestClock {
        fn new() -> Arc<Self> {
            let wall = Arc::new(AtomicU64::new(CLOCK_START));
            let reading = Arc::clone(&wall);
            Arc::new(Self {
                trust: crate::service::net::clock_trust::ClockTrust::new(
                    crate::service::WallClock::from_fn(move || reading.load(Ordering::SeqCst)),
                    Arc::new(crate::grants::policy::UtcFloor::at(0)),
                    Arc::new(kr_transport::clock::ManualClock::new()),
                    Arc::new(kr_ipc::clock::ManualSharedClock::new()),
                    kr_ipc::identity::boot_identity().expect("a boot identity"),
                ),
                devices: crate::service::net::devices::DeviceDirectory::in_memory()
                    .expect("a device store"),
                wall,
                refuses_forgetting: AtomicBool::new(false),
            })
        }

        fn set_wall(&self, ms: u64) {
            self.wall.store(ms, Ordering::SeqCst);
        }
    }

    impl HostClock for TestClock {
        fn watch(
            &self,
            platform_qualified: bool,
        ) -> Option<crate::service::net::clock_trust::Watched> {
            self.trust.watch(&self.devices, platform_qualified).ok()
        }

        fn may_forget_at(&self, _reading_ms: u64) -> bool {
            !self.refuses_forgetting.load(Ordering::SeqCst)
                && self
                    .trust
                    .sample_for_forgetting(&self.devices)
                    .ok()
                    .flatten()
                    .is_some()
        }
    }

    /// A module over `adapter`, with `clock` attached when it is given.
    fn module_on(
        temp: &kr_ipc::testing::TempHost,
        adapter: &kr_worker::action::adapter::RecordedTimeAdapter,
        clock: Option<&Arc<TestClock>>,
    ) -> Arc<AttentionModule> {
        let module = Arc::new(
            AttentionModule::open_over(
                &temp.environment(),
                &kr_ipc::identity::boot_identity().expect("a boot identity"),
                Arc::new(adapter.clone()),
            )
            .expect("the store opens"),
        );
        if let Some(clock) = clock {
            module.attach_clock(Arc::clone(clock) as Arc<dyn HostClock>);
        }
        module
    }

    /// KR-REQ-09.18, KR-REQ-09.19: the store's readings of the wall clock come from the host's one decision about
    /// it. Detached, the wall clock is read as unproven. Attached, a reading carries the host's
    /// wall clock and says it is proven only when the host proves it: the platform's time service
    /// qualifies or the owner has confirmed the clock, nothing is held, and no rollback was found.
    #[test]
    fn a_reading_is_proven_when_the_host_proves_the_clock() {
        let temp = kr_ipc::testing::TempHost::create();
        let adapter = platform(true);
        let clock = TestClock::new();
        let detached = module_on(&temp, &adapter, None);
        assert!(
            !detached.reading().wall_proven,
            "detached it proves nothing"
        );
        drop(detached);

        let module = module_on(&temp, &adapter, Some(&clock));
        let reading = module.reading();
        assert!(reading.wall_proven);
        assert_eq!(
            reading.wall_ms.get(),
            CLOCK_START,
            "on the host's wall clock"
        );

        // The platform's service stops qualifying while the owner has not confirmed the clock: a
        // hold, which the service qualifying again does not lift.
        adapter.set(platform_reading(false));
        assert!(!module.reading().wall_proven);
        adapter.set(platform_reading(true));
        assert!(!module.reading().wall_proven);
        clock
            .trust
            .establish(&clock.devices)
            .expect("the owner establishes");
        adapter.set(platform_reading(false));
        assert!(
            module.reading().wall_proven,
            "the owner's confirmation stands where the platform has none to give"
        );

        clock.set_wall(CLOCK_START - 60_000);
        assert!(!module.reading().wall_proven, "a rollback proves nothing");
    }

    /// Waits for `condition`, which something else makes true, for as long as a loaded runner takes.
    async fn until(what: &str, condition: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !condition() {
            assert!(tokio::time::Instant::now() < deadline, "never: {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// KR-REQ-09.18: a decision the host owes its record is written by the maintenance loop's own
    /// reading, with no request to prompt it. The loop is in the long wait it began while nothing
    /// was owed when a reading finds a rollback and its write is refused. That reading wakes the
    /// loop, which reads again with the write still refused and then waits only the retry, not the
    /// long wait; once the store takes the write again the retry makes it. Without the wake the
    /// loop does not read again within the test's bound, and without the retry it does not write.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_maintenance_loop_wakes_and_retries_to_write_what_the_host_owes() {
        let temp = kr_ipc::testing::TempHost::create();
        let adapter = platform(true);
        let clock = TestClock::new();
        let module = module_on(&temp, &adapter, Some(&clock));
        assert!(module.reading().wall_proven);
        module.maintain(Arc::new(Counting::default()) as Arc<dyn Reach>);
        let waits = || *module.maintenance_waits.borrow();
        let passes = || {
            module
                .decided_on
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .len()
        };
        until("the loop is in its first wait", || waits() >= 1).await;
        let passes_before = passes();

        clock
            .devices
            .with(|connection| {
                connection.execute_batch(
                    "CREATE TRIGGER refuse_the_decision BEFORE UPDATE OF untrusted_at_ms
                     ON network_clock BEGIN SELECT RAISE(ABORT, 'the store is full'); END;",
                )
            })
            .expect("the store takes a trigger");
        clock.set_wall(CLOCK_START - 60_000);
        assert!(!module.reading().wall_proven);
        assert!(clock.trust.owes_a_write(), "the decision is owed");

        until("the woken loop reads again", || passes() > passes_before).await;
        until("and waits for its retry", || waits() >= 2).await;
        assert!(
            clock.trust.owes_a_write(),
            "the store still refused what the woken loop wrote"
        );
        clock
            .devices
            .with(|connection| connection.execute_batch("DROP TRIGGER refuse_the_decision;"))
            .expect("the trigger goes");

        until("the retry writes what is owed", || {
            !clock.trust.owes_a_write()
        })
        .await;
        assert!(
            clock
                .devices
                .clock_record()
                .expect("the record")
                .untrusted_at_ms
                .is_some()
        );
    }

    /// Puts an action record stamped at `recorded_at_ms` into the store of the module over `temp`.
    fn record_action(temp: &kr_ipc::testing::TempHost, id: &str, recorded_at_ms: u64) {
        let store =
            rusqlite::Connection::open(temp.environment().state_dir().join("attention.sqlite3"))
                .expect("opens the attention store");
        store
            .busy_timeout(Duration::from_secs(10))
            .expect("waits for the module's own use");
        store
            .execute(
                "INSERT INTO attention_actions
                     (actor, action_id, method, digest, answer, recorded_at_ms)
                 VALUES ('a', ?1, 'attention.acknowledge', x'00', x'00', ?2)",
                rusqlite::params![id, i64::try_from(recorded_at_ms).expect("a time")],
            )
            .expect("the attention store takes a record");
    }

    fn recorded_actions(temp: &kr_ipc::testing::TempHost) -> Vec<String> {
        let store =
            rusqlite::Connection::open(temp.environment().state_dir().join("attention.sqlite3"))
                .expect("opens the attention store");
        let mut statement = store
            .prepare("SELECT action_id FROM attention_actions ORDER BY action_id")
            .expect("prepares");
        statement
            .query_map([], |row| row.get(0))
            .expect("reads")
            .collect::<std::result::Result<_, _>>()
            .expect("the rows")
    }

    /// KR-REQ-09.14, KR-REQ-09.18: a reading from before the owner corrected a wrong clock never reaches a record
    /// stamped after the correction. The wall clock reads a late moment, the host answers that the
    /// store may forget, and the pass stops before it takes the store. The wall clock is corrected
    /// back by a hundred days and the owner establishes it; a record is stamped at the corrected
    /// moment. The pass counts its cutoff from the earlier of its two readings, so the record
    /// stamped after the correction is kept while the old one is forgotten.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_reading_from_before_a_correction_forgets_nothing_stamped_after_it() {
        let temp = kr_ipc::testing::TempHost::create();
        let adapter = platform(true);
        let clock = TestClock::new();
        let module = module_on(&temp, &adapter, Some(&clock));
        let late = CLOCK_START + 100 * 86_400_000;
        clock.set_wall(late);
        assert!(module.reading().wall_proven, "a step forward is accepted");
        record_action(&temp, "old", 1);

        let (arrived, go) = module.after_the_clock_answer.arm();
        let pass = tokio::spawn({
            let module = Arc::clone(&module);
            async move { module.tick_and_forget(0).await }
        });
        tokio::task::spawn_blocking(move || arrived.recv_timeout(Duration::from_secs(10)))
            .await
            .expect("joins")
            .expect("the pass reached the clock question");

        clock.set_wall(CLOCK_START);
        clock
            .trust
            .establish(&clock.devices)
            .expect("the owner establishes");
        record_action(&temp, "new", CLOCK_START);
        go.send(()).expect("the pass goes on");
        let (_, marker) = pass.await.expect("the pass ends").expect("the pass runs");

        assert_eq!(
            recorded_actions(&temp),
            vec!["new".to_owned()],
            "the record stamped after the correction is kept, and the old one is forgotten"
        );
        assert_eq!(
            marker, CLOCK_START,
            "the schedule moves to the reading the cutoff was counted from, not to the late one"
        );

        // The marker the pass returned is what the next pass is given, and it forgets what has
        // since outlived its retention.
        clock.set_wall(CLOCK_START + 31 * 86_400_000);
        module.tick_and_forget(marker).await.expect("the pass runs");
        assert!(recorded_actions(&temp).is_empty());
    }

    /// KR-REQ-09.14, KR-REQ-09.18: a forgetting is not made while the host owes its record a write
    /// that the final reading found. The host answers that the store may forget and the pass stops
    /// before it takes the store; the owner then establishes the clock back at the corrected
    /// moment, a record is stamped, the store refuses the anchor's write and the clock steps a
    /// month forward. The final reading owes its anchor, though it is proven and its cutoff would
    /// reach the record stamped after the correction: nothing is forgotten.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_final_reading_that_leaves_a_write_owed_forgets_nothing() {
        let temp = kr_ipc::testing::TempHost::create();
        let adapter = platform(true);
        let clock = TestClock::new();
        let module = module_on(&temp, &adapter, Some(&clock));
        clock.set_wall(CLOCK_START + 100 * 86_400_000);
        assert!(module.reading().wall_proven);
        record_action(&temp, "old", 1);

        let (arrived, go) = module.after_the_clock_answer.arm();
        let pass = tokio::spawn({
            let module = Arc::clone(&module);
            async move { module.tick_and_forget(0).await }
        });
        tokio::task::spawn_blocking(move || arrived.recv_timeout(Duration::from_secs(10)))
            .await
            .expect("joins")
            .expect("the pass reached the clock question");

        clock.set_wall(CLOCK_START);
        clock
            .trust
            .establish(&clock.devices)
            .expect("the owner establishes");
        record_action(&temp, "new", CLOCK_START);
        clock
            .devices
            .with(|connection| {
                connection.execute_batch(
                    "CREATE TRIGGER refuse_the_anchor BEFORE UPDATE OF anchor_wall_ms
                     ON network_clock BEGIN SELECT RAISE(ABORT, 'the store is full'); END;",
                )
            })
            .expect("the store takes a trigger");
        clock.set_wall(CLOCK_START + 31 * 86_400_000);
        go.send(()).expect("the pass goes on");
        pass.await.expect("the pass ends").expect("the pass runs");

        assert_eq!(
            recorded_actions(&temp),
            vec!["new".to_owned(), "old".to_owned()],
            "nothing is forgotten while the host owes its record the step"
        );
    }

    /// KR-REQ-09.14: a schedule that stands ahead of the clock is not waited for. The last
    /// forgetting was counted from a reading a correction has since taken back by a hundred days;
    /// once the owner has established the clock the next pass is due at once, not when the clock
    /// has caught up with that reading.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_schedule_ahead_of_the_clock_does_not_stall_forgetting() {
        let temp = kr_ipc::testing::TempHost::create();
        let adapter = platform(true);
        let clock = TestClock::new();
        let module = module_on(&temp, &adapter, Some(&clock));
        assert!(module.reading().wall_proven);
        record_action(&temp, "old", 1);
        clock.set_wall(CLOCK_START + 100 * 86_400_000);
        assert!(module.reading().wall_proven);

        let ahead = CLOCK_START + 200 * 86_400_000;
        module.tick_and_forget(ahead).await.expect("the pass runs");
        assert!(recorded_actions(&temp).is_empty());
    }

    /// KR-REQ-09.14: a forgetting the host refuses is not made, whatever the store's own reading
    /// says. The store's reading is proven and the records have outlived their retention; the host
    /// answers that it may not forget, as it does while this boot's clock continuity is lost or
    /// the floor is owed its record, and the records stay until it may.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_forgetting_the_host_refuses_is_not_made_on_a_proven_reading() {
        let temp = kr_ipc::testing::TempHost::create();
        let adapter = platform(true);
        let clock = TestClock::new();
        let module = module_on(&temp, &adapter, Some(&clock));
        assert!(module.reading().wall_proven);
        record_action(&temp, "old", 1);
        clock.set_wall(CLOCK_START + 100 * 86_400_000);
        assert!(module.reading().wall_proven, "the reading is proven");

        clock.refuses_forgetting.store(true, Ordering::SeqCst);
        module.tick_and_forget(0).await.expect("the pass runs");
        assert_eq!(recorded_actions(&temp), vec!["old".to_owned()]);
        clock.refuses_forgetting.store(false, Ordering::SeqCst);
        module.tick_and_forget(0).await.expect("the pass runs");
        assert!(recorded_actions(&temp).is_empty());
    }

    /// Nothing is forgotten while the host holds the clock against its own reading: a pass on a
    /// clock that went backwards keeps every record.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_pass_on_a_clock_that_went_backwards_forgets_nothing() {
        let temp = kr_ipc::testing::TempHost::create();
        let adapter = platform(true);
        let clock = TestClock::new();
        let module = module_on(&temp, &adapter, Some(&clock));
        assert!(module.reading().wall_proven);
        record_action(&temp, "old", 1);
        clock.set_wall(CLOCK_START - 60_000);
        assert!(!module.reading().wall_proven);
        clock.set_wall(CLOCK_START + 100 * 86_400_000);

        module.tick_and_forget(0).await.expect("the pass runs");
        assert_eq!(recorded_actions(&temp), vec!["old".to_owned()]);
        clock
            .trust
            .establish(&clock.devices)
            .expect("the owner establishes");
        module.tick_and_forget(0).await.expect("the pass runs");
        assert!(recorded_actions(&temp).is_empty());
    }

    /// A request's bound covers the wait for the connection's writer as well as the answer, so a
    /// worker that stops reading holds nothing past it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_is_bounded_whole() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let (link, _reader, _writer) =
            linked(&temp, 1, &module, SessionId::new(kr_ipc::new_uuid())).await;
        let bound = Duration::from_millis(200);

        // The request is bounded: it comes back unanswered, which the case waits for on its own
        // liveness bound and not on a figure of its own.
        let unanswered = tokio::time::timeout(
            WRITER_LIVENESS,
            link.ask(
                ControlFrame::AttentionText(AttentionTextRequest {
                    request_id: RequestId::new(1),
                    records: Vec::new(),
                    recorded_generation: Nullable::null(),
                }),
                RequestId::new(1),
                bound,
            ),
        )
        .await
        .expect("a request with no answer comes back");
        assert!(unanswered.is_none());
        assert!(
            !link.closed.load(Ordering::SeqCst),
            "a request written whole leaves the link usable"
        );

        // The writer is held for the whole of the next request: a wait for it that did not count
        // against the bound would never come back.
        let held = link.writer.lock().await;
        let waited = tokio::time::timeout(
            WRITER_LIVENESS,
            link.ask(
                ControlFrame::AttentionText(AttentionTextRequest {
                    request_id: RequestId::new(2),
                    records: Vec::new(),
                    recorded_generation: Nullable::null(),
                }),
                RequestId::new(2),
                bound,
            ),
        )
        .await
        .expect("the wait for the writer counts against the bound");
        assert!(waited.is_none());
        drop(held);
    }

    /// What the offer says of the one item the store holds, with the session in the state `label`
    /// names.
    fn offered_for(module: &AttentionModule, label: &str, expected: bool) {
        let offered = module
            .take_for_delivery(|store, offer| {
                store
                    .engine()
                    .expect("the store is this owner's")
                    .items()
                    .map(offer)
                    .collect::<Vec<_>>()
            })
            .expect("the store is taken");
        assert_eq!(offered.len(), 1, "{label}: the store holds the one item");
        assert_eq!(offered[0], expected, "{label}");
    }

    /// The delivery consumer is offered an announcement only while the store reads its session or
    /// has finished reading it: one about a session being closed, or neither read nor finished, ends
    /// with the session's own journal, so it is held back until the store lets it go. A session
    /// closed over a worker the host could not account for is held back after it is finished too.
    /// Each state is set against the one before it that lets the item through, so each held-back
    /// answer is that state's own. The control: an item of the environment itself is always
    /// offered.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_offer_holds_back_a_session_that_is_being_closed_and_one_that_is_not_read() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        // A failed command, which is an item that outlives its session, unlike a pending approval.
        let failed = |cursor: kr_attention::EventCursor| {
            SourceEvent::new(
                cursor,
                TimestampMs::new(kr_ipc::now_ms().get()),
                EventKind::CommandCompleted {
                    session_id,
                    command: "make".to_owned(),
                    exit_code: 2,
                },
            )
        };
        module
            .observe(&[failed(kr_attention::EventCursor::in_session(
                session_id,
                AttentionSource::Receipts,
                1,
            ))])
            .expect("the store records the failure");

        offered_for(&module, "neither read nor finished", false);

        let _worker = linked(&temp, 1, &module, session_id).await;
        offered_for(&module, "read", true);
        module.origins().closing.insert(session_id);
        offered_for(&module, "being closed", false);
        module.origins().closing.remove(&session_id);
        offered_for(&module, "read again", true);

        module.origins().links.remove(&session_id);
        module.finalise(session_id).expect("the session ends");
        offered_for(&module, "finished", true);
        module.origins().unaccounted.insert(session_id);
        offered_for(&module, "closed over a worker nobody accounts for", false);

        // The control: the environment's own item is not about any session.
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        module
            .observe(&[failed(kr_attention::EventCursor::new(
                AttentionSource::Receipts,
                1,
            ))])
            .expect("the store records the failure");
        offered_for(&module, "an item of the environment", true);

        // A pending approval an environment record raises about a session ends with the session
        // as one of the session's own does, so it is held back while the session is being closed.
        // The controls: it is offered for a session the host has not read, which nothing would
        // ever let go of otherwise, and again once the closing is over.
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let named = SessionId::new(kr_ipc::new_uuid());
        module
            .observe(&[SourceEvent::new(
                kr_attention::EventCursor::new(AttentionSource::Receipts, 1),
                TimestampMs::new(kr_ipc::now_ms().get()),
                EventKind::ApprovalRequested {
                    request_id: kr_protocol::ids::ApprovalRequestId::new("req-1")
                        .expect("an identifier"),
                    session_id: named,
                    summary: String::new(),
                },
            )])
            .expect("the store records the approval");
        offered_for(&module, "an approval naming a session not read", true);
        module.origins().ended.insert(named);
        offered_for(&module, "an approval naming a session being closed", false);
        module.origins().ended.remove(&named);
        offered_for(
            &module,
            "an approval naming a session no longer closing",
            true,
        );
    }

    /// What the offer says of each session's one item, by session.
    fn offered_by_session(module: &AttentionModule) -> BTreeMap<SessionId, bool> {
        module
            .take_for_delivery(|store, offer| {
                store
                    .engine()
                    .expect("the store is this owner's")
                    .items()
                    .filter_map(|item| item.session().map(|session| (session, offer(item))))
                    .collect::<BTreeMap<_, _>>()
            })
            .expect("the store is taken")
    }

    /// A page that carries one waiting-agent row of a session, recorded at `at_ms`, with or
    /// without a terminal attached.
    fn waiting_page(session_id: SessionId, at_ms: u64, terminal: bool) -> AttentionSourcePage {
        let mut page = question_page(session_id);
        page.questions.records.clear();
        page.host_events.head = U64::new(1);
        page.host_events.records.push(AttentionHostRecord {
            sequence: U64::new(1),
            notification: false,
            recorded_at_ms: TimestampMs::new(at_ms),
            text: Nullable::null(),
            fingerprint: Nullable::null(),
            adapter: Nullable::null(),
            session_event: Some(kr_protocol::attention::SessionEventNotice::AgentSignal(
                kr_protocol::signal::AgentSignalNotice {
                    process: kr_protocol::identity::ProcessStartIdentity::new(
                        41,
                        kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                        9,
                    ),
                    source: kr_protocol::scalars::Digest256::from_bytes([1; 32]),
                    change: kr_protocol::signal::AgentSignalChange::Waiting,
                    product: Nullable(Some(kr_protocol::signal::SignalAgent::ClaudeCode)),
                    terminal,
                    typed: false,
                },
            )),
        });
        page
    }

    /// The wait a row raises names a product only where the row carries one: a program the worker's
    /// table does not know raises the wait with no product, and a known one with its product's own
    /// name. Nothing else of the row reaches the item's words.
    #[test]
    fn a_wait_of_a_program_the_table_does_not_know_raises_the_wait_with_no_product() {
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let known = waiting_page(session_id, CLOCK_START, false)
            .host_events
            .records
            .remove(0);
        let mut unknown = known.clone();
        if let Some(kr_protocol::attention::SessionEventNotice::AgentSignal(signal)) =
            unknown.session_event.as_mut()
        {
            signal.product = Nullable(None);
        }
        assert!(
            matches!(
                host_event(session_id, &unknown).kind,
                EventKind::AgentWaiting { ref product, .. } if product.is_empty()
            ),
            "a row that names no product raises a wait that names none"
        );
        assert!(
            matches!(
                host_event(session_id, &known).kind,
                EventKind::AgentWaiting { ref product, .. } if product == "Claude Code"
            ),
            "the control: a row of a known product names it"
        );
    }

    /// Of the three changes that settle an agent's record, a turn that begins and a turn that was
    /// cut short show the agent went on; the end of the record does not, so a finished turn stands.
    #[test]
    fn only_the_end_of_the_record_does_not_show_the_agent_went_on() {
        use kr_protocol::signal::AgentSignalChange;
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let waiting = waiting_page(session_id, CLOCK_START, false)
            .host_events
            .records
            .remove(0);
        for (change, went_on) in [
            (AgentSignalChange::Working, true),
            (AgentSignalChange::Idle, true),
            (AgentSignalChange::Ended, false),
        ] {
            let mut record = waiting.clone();
            if let Some(kr_protocol::attention::SessionEventNotice::AgentSignal(signal)) =
                record.session_event.as_mut()
            {
                signal.change = change;
            }
            assert!(
                matches!(
                    host_event(session_id, &record).kind,
                    EventKind::AgentSettled { went_on: settled, .. } if settled == went_on
                ),
                "{change:?} settles the record with went_on {went_on}"
            );
        }
    }

    /// The finished turn a row raises names a product the same way: only where the row carries
    /// one, and with the product's own name.
    #[test]
    fn a_finished_turn_of_a_program_the_table_does_not_know_raises_it_with_no_product() {
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let mut known = waiting_page(session_id, CLOCK_START, false)
            .host_events
            .records
            .remove(0);
        if let Some(kr_protocol::attention::SessionEventNotice::AgentSignal(signal)) =
            known.session_event.as_mut()
        {
            signal.change = kr_protocol::signal::AgentSignalChange::Done;
        }
        let mut unknown = known.clone();
        if let Some(kr_protocol::attention::SessionEventNotice::AgentSignal(signal)) =
            unknown.session_event.as_mut()
        {
            signal.product = Nullable(None);
        }
        assert!(
            matches!(
                host_event(session_id, &unknown).kind,
                EventKind::AgentDone { ref product, .. } if product.is_empty()
            ),
            "a row that names no product raises a finished turn that names none"
        );
        assert!(
            matches!(
                host_event(session_id, &known).kind,
                EventKind::AgentDone { ref product, .. } if product == "Claude Code"
            ),
            "the control: a row of a known product names it"
        );
    }

    /// A wait that began with a terminal attached is not offered for a push until its grace has
    /// run out, to the millisecond of the machine's continuous clock: held at 19 seconds, offered at
    /// 20, and the wall clock going back while it runs changes neither. The control: a wait that
    /// began with no terminal attached is offered at once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wait_that_began_at_a_terminal_is_offered_when_its_grace_has_run_out() {
        let temp = kr_ipc::testing::TempHost::create();
        let clock = TestClock::new();
        let steady = kr_ipc::clock::ManualSharedClock::new();
        let module = Arc::new(
            AttentionModule::open_over(
                &temp.environment(),
                &kr_ipc::identity::boot_identity().expect("a boot identity"),
                Arc::new(platform(true)),
            )
            .expect("the store opens")
            .on_clock(Arc::new(steady.clone())),
        );
        module.attach_clock(Arc::clone(&clock) as Arc<dyn HostClock>);
        let at_a_terminal = SessionId::new(kr_ipc::new_uuid());
        let alone = SessionId::new(kr_ipc::new_uuid());
        let _near = linked(&temp, 1, &module, at_a_terminal).await;
        let _far = linked(&temp, 2, &module, alone).await;
        let waiting = |session_id: SessionId| {
            SourceEvent::new(
                kr_attention::EventCursor::in_session(session_id, AttentionSource::HostEvents, 1),
                TimestampMs::new(CLOCK_START),
                EventKind::AgentWaiting {
                    session_id,
                    pid: 41,
                    start_value: 9,
                    source: "aa".to_owned(),
                    product: "Claude Code".to_owned(),
                },
            )
        };
        module
            .observe(&[waiting(at_a_terminal), waiting(alone)])
            .expect("the store records both waits");
        clock.set_wall(CLOCK_START);
        module.note_signal_rows(
            at_a_terminal,
            &waiting_page(at_a_terminal, CLOCK_START, true),
        );
        module.note_signal_rows(alone, &waiting_page(alone, CLOCK_START, false));

        let mut passed = 0;
        for (after_ms, held) in [(0, true), (19_000, true), (19_999, true), (20_000, false)] {
            // The wall clock goes back as the grace runs; the continuous clock goes forward.
            clock.set_wall(CLOCK_START - after_ms);
            steady.advance(Duration::from_millis(after_ms - passed));
            passed = after_ms;
            let offered = offered_by_session(&module);
            assert_eq!(offered.len(), 2, "both waits stand, at +{after_ms} ms");
            assert_eq!(
                offered[&at_a_terminal], !held,
                "a wait that began at a terminal, at +{after_ms} ms"
            );
            assert!(
                offered[&alone],
                "a wait that began with no terminal is never held, at +{after_ms} ms"
            );
        }
    }

    /// An announcement the store decides is stamped with the privacy state the daemon publishes at
    /// the moment it is decided, so that what is decided while privacy mode is on can be told from
    /// what is decided after by that state and not by a clock. The control: a module that was
    /// attached no privacy state stamps nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_decision_is_stamped_with_the_privacy_state_the_daemon_publishes() {
        let failure = |session_id: SessionId| {
            SourceEvent::new(
                kr_attention::EventCursor::in_session(session_id, AttentionSource::Receipts, 1),
                TimestampMs::new(kr_ipc::now_ms().get()),
                EventKind::CommandCompleted {
                    session_id,
                    command: "make".to_owned(),
                    exit_code: 2,
                },
            )
        };
        let stamped = |module: &AttentionModule| {
            module
                .take_for_delivery(|store, _| {
                    store
                        .engine()
                        .expect("the store is this owner's")
                        .items()
                        .map(|item| item.decided_privacy)
                        .collect::<Vec<_>>()
                })
                .expect("the store is taken")
        };

        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        module.attach_privacy(crate::privacy::PrivacyState::at(
            crate::privacy::Published {
                generation: kr_worker::privacy::PrivacyGeneration::new(3),
                private: true,
                ..crate::privacy::Published::default()
            },
        ));
        module
            .observe(&[failure(SessionId::new(kr_ipc::new_uuid()))])
            .expect("the store records the failure");
        assert_eq!(
            stamped(&module),
            vec![Some(kr_attention::PrivacyStamp {
                generation: 3,
                private: true
            })]
        );

        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        module
            .observe(&[failure(SessionId::new(kr_ipc::new_uuid()))])
            .expect("the store records the failure");
        assert_eq!(stamped(&module), vec![None]);
    }

    /// A page is decided on the blocking pool and never on a thread of the runtime that read it. A
    /// pass that decides takes the privacy state's read side, which a change of privacy mode that is
    /// waiting for a send on the wire makes wait, and the send's exchange needs the runtime's own
    /// threads: a pass that waited on one would hold it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_is_decided_off_the_runtimes_threads() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
        let polled_on = tokio::spawn({
            let module = Arc::clone(&module);
            let link = Arc::clone(&link);
            async move {
                let polled_on = std::thread::current().id();
                module
                    .take_page(
                        session_id,
                        &link,
                        Cursors::default(),
                        &question_page(session_id),
                    )
                    .await
                    .expect("the page is taken");
                polled_on
            }
        })
        .await
        .expect("the task ends");
        let decided = module.decided_on.lock().expect("not poisoned").clone();
        assert_eq!(decided.len(), 1, "one pass decided the page");
        assert_ne!(
            decided[0], polled_on,
            "the page was decided on the thread that read it"
        );
    }

    /// The commits another connection makes to the attention store's file, as SQLite counts them:
    /// the number a connection reads with `PRAGMA data_version` changes when any other connection
    /// has committed since it last looked.
    struct Commits {
        observer: rusqlite::Connection,
        last: std::cell::Cell<i64>,
    }

    impl Commits {
        fn of(temp: &kr_ipc::testing::TempHost) -> Self {
            let observer = rusqlite::Connection::open(
                temp.environment().state_dir().join("attention.sqlite3"),
            )
            .expect("opens the attention store");
            observer
                .busy_timeout(Duration::from_secs(10))
                .expect("a busy timeout");
            Self {
                observer,
                last: std::cell::Cell::new(-1),
            }
        }

        /// Whether another connection committed since the last call.
        fn since_last(&self) -> bool {
            let version: i64 = self
                .observer
                .query_row("PRAGMA data_version", [], |row| row.get(0))
                .expect("a data version");
            let before = self.last.replace(version);
            before != version
        }
    }

    /// A complete page that carries no record, from a session whose origin has no
    /// timer, is neither written to the store nor does it wake the maintenance loop: an idle
    /// session's worker answers its held request with one every thirty seconds, and each of them
    /// used to commit twice and make the loop commit a third time. The control is the same
    /// session once it has an item nobody has decided about: the page's certificate is what lets
    /// that be decided, so the page takes the full path and decides it.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_empty_page_from_an_idle_session_writes_nothing_and_one_that_decides_something_does()
    {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
        let commits = Commits::of(&temp);
        // The wake the setup may have left is not the pages'.
        let _ = tokio::time::timeout(Duration::ZERO, module.wake.notified()).await;
        let _ = commits.since_last();

        let empty = AttentionSourcePage {
            built_at_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms()),
            ..question_page_without_a_question()
        };
        for _ in 0..5 {
            let taken = module
                .take_page(session_id, &link, Cursors::default(), &empty)
                .await
                .expect("the page is taken");
            assert!(matches!(taken, Taken::Complete));
        }
        assert!(!commits.since_last(), "five empty pages committed nothing");
        assert!(
            tokio::time::timeout(Duration::ZERO, module.wake.notified())
                .await
                .is_err(),
            "and woke nobody"
        );
        assert!(
            module
                .certificates()
                .at(&Origin::Session(session_id))
                .is_some(),
            "the page still certified the session's origin"
        );

        // The control, for a session nothing has certified: a page that raises an item and
        // certifies nothing leaves it undecided, and the next empty page's certificate decides it,
        // so that page is written.
        let other = SessionId::new(kr_ipc::new_uuid());
        let (other_link, _other_reader, _other_writer) = linked(&temp, 2, &module, other).await;
        let mut partial = question_page(other);
        partial.questions.head = U64::new(2);
        let taken = module
            .take_page(other, &other_link, Cursors::default(), &partial)
            .await
            .expect("the page is taken");
        assert!(matches!(taken, Taken::Partial));
        assert_eq!(decisions(&module)[0].0, None, "nothing decided it yet");
        let _ = commits.since_last();
        let taken = module
            .take_page(
                other,
                &other_link,
                Cursors {
                    questions: 2,
                    ..Cursors::default()
                },
                &AttentionSourcePage {
                    questions: AttentionQuestionSlice {
                        head: U64::new(2),
                        records: Vec::new(),
                    },
                    ..empty
                },
            )
            .await
            .expect("the page is taken");
        assert!(matches!(taken, Taken::Complete));
        assert!(
            commits.since_last(),
            "the page that decides something is written"
        );
        assert!(
            decisions(&module)[0].0.is_some(),
            "and the certificate decided the item"
        );
    }

    /// A store that another process has taken is still found by the page that comes
    /// after the taking and stops the link, as it was before an empty page was taken without a
    /// write: the quiet path does not read a store it cannot read as one with nothing to decide.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_store_another_process_took_still_stops_the_link_that_brings_an_empty_page() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
        let empty = AttentionSourcePage {
            built_at_boot_ms: U64::new(kr_ipc::clock::boot_elapsed_ms()),
            ..question_page_without_a_question()
        };
        let taken = module
            .take_page(session_id, &link, Cursors::default(), &empty)
            .await
            .expect("the store is this module's");
        assert!(matches!(taken, Taken::Complete));

        // Another process takes the claim on the store's file; the module learns it at its next
        // write, which the maintenance loop makes at least once a minute.
        Commits::of(&temp)
            .observer
            .execute("UPDATE attention_owner SET claim = claim + 1", [])
            .expect("the claim is taken");
        let _ = module.tick_and_forget(0).await;
        assert!(
            module
                .take_page(session_id, &link, Cursors::default(), &empty)
                .await
                .is_err(),
            "the page that comes after the taking is refused, not taken as an idle one"
        );
    }

    /// The maintenance tick is decided on the blocking pool too, and never on the runtime's own
    /// thread: the runtime here has the one, so a tick that waited on it would hold the whole
    /// runtime.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn the_maintenance_tick_is_decided_off_the_runtimes_threads() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let worker = tokio::spawn(async { std::thread::current().id() })
            .await
            .expect("the worker answers");
        module.maintain(Arc::new(Stub { unaccounted: false }) as Arc<dyn Reach>);
        let deadline = Instant::now() + Duration::from_secs(30);
        while module.decided_on.lock().expect("not poisoned").is_empty() {
            assert!(
                Instant::now() < deadline,
                "the maintenance loop never ticked"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let decided = module.decided_on.lock().expect("not poisoned").clone();
        assert!(
            decided.iter().all(|thread| *thread != worker),
            "the maintenance tick was decided on the runtime's thread"
        );
    }

    /// What each item of `module` was last decided at, and under which privacy state.
    fn decisions(
        module: &AttentionModule,
    ) -> Vec<(Option<TimestampMs>, Option<kr_attention::PrivacyStamp>)> {
        module
            .take_for_delivery(|store, _| {
                store
                    .engine()
                    .expect("the store is this owner's")
                    .items()
                    .map(|item| (item.last_notified_ms, item.decided_privacy))
                    .collect::<Vec<_>>()
            })
            .expect("the store is taken")
    }

    /// The privacy state the stamp tests publish: generation 3, on.
    fn private_in_generation_three() -> (crate::privacy::PrivacyState, kr_attention::PrivacyStamp) {
        (
            crate::privacy::PrivacyState::at(crate::privacy::Published {
                generation: kr_worker::privacy::PrivacyGeneration::new(3),
                private: true,
                ..crate::privacy::Published::default()
            }),
            kr_attention::PrivacyStamp {
                generation: 3,
                private: true,
            },
        )
    }

    /// A page that certifies its session decides what it raised under the privacy state the daemon
    /// publishes, and stamps it. The control: a module attached no state stamps nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_stamps_what_it_decides_with_the_privacy_state() {
        for attached in [true, false] {
            let temp = kr_ipc::testing::TempHost::create();
            let module = self::module(&temp);
            let (state, stamp) = private_in_generation_three();
            if attached {
                module.attach_privacy(state);
            }
            let session_id = SessionId::new(kr_ipc::new_uuid());
            let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
            module
                .take_page(
                    session_id,
                    &link,
                    Cursors::default(),
                    &question_page(session_id),
                )
                .await
                .expect("the page is taken");
            let decided = decisions(&module);
            assert_eq!(decided.len(), 1, "one item");
            assert!(decided[0].0.is_some(), "the page decided it");
            assert_eq!(
                decided[0].1,
                attached.then_some(stamp),
                "attached {attached}"
            );
        }
    }

    /// The maintenance tick decides what a certificate that arrived since the last pass lets be
    /// decided, under the privacy state the daemon publishes, and stamps it. The item is raised by a
    /// page that certifies nothing, so only the tick can decide it. The control: a module attached
    /// no state stamps nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_maintenance_tick_stamps_what_it_decides_with_the_privacy_state() {
        for attached in [true, false] {
            let temp = kr_ipc::testing::TempHost::create();
            let module = self::module(&temp);
            let (state, stamp) = private_in_generation_three();
            if attached {
                module.attach_privacy(state);
            }
            let session_id = SessionId::new(kr_ipc::new_uuid());
            let (link, _reader, _writer) = linked(&temp, 1, &module, session_id).await;
            // A page that is not the end of what the session recorded: it raises the item and
            // certifies nothing, so nothing is decided yet.
            let mut partial = question_page(session_id);
            partial.questions.head = U64::new(2);
            let taken = module
                .take_page(session_id, &link, Cursors::default(), &partial)
                .await
                .expect("the page is taken");
            assert!(matches!(taken, Taken::Partial));
            let undecided = decisions(&module);
            assert_eq!(undecided.len(), 1, "one item");
            assert_eq!(undecided[0].0, None, "nothing decided it yet");

            module
                .origins()
                .certified
                .insert(session_id, kr_ipc::clock::boot_elapsed_ms());
            module.maintain(Arc::new(Stub { unaccounted: false }) as Arc<dyn Reach>);
            module.wake.notify_one();
            let deadline = Instant::now() + Duration::from_secs(30);
            while decisions(&module)[0].0.is_none() {
                assert!(
                    Instant::now() < deadline,
                    "the maintenance tick never decided the item"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                decisions(&module)[0].1,
                attached.then_some(stamp),
                "attached {attached}"
            );
        }
    }

    /// The store's reading of the workflow journal keeps no timer, and the one pass it
    /// makes when it starts is the only one while the journal brings no attention record: not for
    /// the registration that pass writes, and not for what another reader of the journal writes
    /// (a second consumer's registration). Every pass reads the host's clock, so a pass nothing
    /// asked for is a clock reading at a moment nothing chose.
    #[tokio::test(start_paused = true)]
    async fn the_reader_of_the_workflow_journal_makes_one_pass_at_its_start_and_none_for_what_brings_no_record()
     {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let journal = Arc::new(WorkflowStore::in_memory().expect("a journal"));
        module.consume_automation(Arc::clone(&journal)).await;
        let passes = || module.automation_passes.load(Ordering::SeqCst);
        assert_eq!(passes(), 1, "the first pass was made");
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        assert_eq!(passes(), 1, "an hour of waiting made no second pass");
        journal
            .register_consumer("another-reader", &[], kr_ipc::now_ms().get())
            .expect("another reader registers");
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        assert_eq!(passes(), 1, "a change that brings no record made no pass");
    }

    /// A pass over the workflow journal that writes and then fails, every time, is
    /// made once in each interval, and when the cause is taken away without a write to the journal
    /// the next try finds it. The trigger refuses the store's subscription after its consumer's row
    /// is written, so each pass counts a change in the journal and fails with it rolled back, and
    /// the change it counted is the signal the pass waits on.
    #[tokio::test(start_paused = true)]
    async fn a_pass_over_the_workflow_journal_that_keeps_failing_is_made_once_in_each_interval() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let directory = tempfile::tempdir().expect("a directory");
        let journal = Arc::new(WorkflowStore::open(directory.path()).expect("a journal"));
        let other = rusqlite::Connection::open(
            directory
                .path()
                .join(kr_automation::store::WORKFLOW_DB_NAME),
        )
        .expect("the journal's file opens");
        other
            .busy_timeout(Duration::from_secs(10))
            .expect("a busy timeout");
        other
            .execute_batch(
                "CREATE TRIGGER refuse_subscription BEFORE INSERT ON event_subscriptions
                 BEGIN SELECT RAISE(ABORT, 'refused'); END;",
            )
            .expect("a trigger");
        module.consume_automation(Arc::clone(&journal)).await;
        tokio::time::sleep(AUTOMATION_EVERY * 10).await;
        let made = module.automation_passes.load(Ordering::SeqCst);
        assert!(
            (1..=12).contains(&made),
            "ten intervals of a failure that persists made {made} passes"
        );
        assert_eq!(
            journal
                .consumer_position(ATTENTION_CONSUMER)
                .expect("the journal reads"),
            None,
            "the store is not registered while the cause stands"
        );
        other
            .execute_batch("DROP TRIGGER refuse_subscription;")
            .expect("the trigger goes");
        tokio::time::sleep(AUTOMATION_EVERY * 2).await;
        assert_eq!(
            journal
                .consumer_position(ATTENTION_CONSUMER)
                .expect("the journal reads"),
            Some(0),
            "and is, once the cause is gone"
        );
    }

    /// Commits one event of the workflow journal's stream, in an action of its own.
    fn record_in_the_journal(
        journal: &WorkflowStore,
        kind: &kr_automation::store::JournalEventKind,
    ) {
        let admit = || Ok(());
        let key = kr_automation::ActionKey {
            actor_id: "local:test".to_owned(),
            action_id: kr_ipc::new_uuid().to_string(),
            method: "workflow.run".to_owned(),
            digest: vec![1],
        };
        journal
            .act(
                &kr_automation::Submitted {
                    answered: None,
                    key: &key,
                    admission: &admit,
                    caller_grant: None,
                },
                kr_ipc::now_ms().get(),
                |journal| {
                    journal.record_event(kind, kr_ipc::now_ms().get())?;
                    Ok((kr_automation::ActionRecord::done(&"recorded")?, ()))
                },
            )
            .expect("the journal commits the action");
    }

    /// KR-REQ-25.01, KR-REQ-25.03: what the workflow journal records for the attention store, a
    /// workflow paused by one of its limits, reaches the inbox when it is committed, by the
    /// journal's own signal and with no timer to find it.
    #[tokio::test(start_paused = true)]
    async fn a_pause_the_workflow_journal_records_reaches_the_inbox_without_a_timer() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let journal = Arc::new(WorkflowStore::in_memory().expect("a journal"));
        module.consume_automation(Arc::clone(&journal)).await;
        tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        let items = |module: &Arc<AttentionModule>| {
            module
                .store()
                .expect("the store")
                .inbox(&owner(), &Viewer::Owner, true)
                .expect("the inbox")
                .len()
        };
        assert_eq!(items(&module), 0, "nothing is paused");

        record_in_the_journal(
            &journal,
            &kr_automation::store::JournalEventKind::WorkflowPaused {
                workflow_id: kr_protocol::ids::WorkflowId::new(kr_ipc::new_uuid()),
                revision: 1,
                reason: "max_concurrent_runs".to_owned(),
            },
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(items(&module), 1, "the pause is in the inbox");
    }

    /// The store reads the workflow journal's records on the journal's signal and has
    /// no deadline of its own for them. That rests on one property of what those records raise,
    /// which this holds for the records the journal writes: once the store has read them and
    /// certified the environment, none of the environment's items waits for a time, whether the
    /// record paused a workflow, stopped a chain or ended a pause. An item that did wait (a
    /// reminder, or a repeat) would need a timer, and the reader of the journal keeps none.
    #[tokio::test(flavor = "multi_thread")]
    async fn no_record_the_workflow_journal_raises_leaves_the_environment_with_a_deadline() {
        use kr_automation::store::JournalEventKind;
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let journal = Arc::new(WorkflowStore::in_memory().expect("a journal"));
        let workflow_id = kr_protocol::ids::WorkflowId::new(kr_ipc::new_uuid());
        let waiting = |module: &Arc<AttentionModule>| {
            module
                .store()
                .expect("the store")
                .next_deadline_of(&Origin::Environment, module.reading())
                .expect("the engine answers")
        };

        record_in_the_journal(
            &journal,
            &JournalEventKind::WorkflowPaused {
                workflow_id,
                revision: 1,
                reason: "max_concurrent_runs".to_owned(),
            },
        );
        record_in_the_journal(
            &journal,
            &JournalEventKind::CausalLimit {
                causal_root_id: kr_protocol::ids::CausalRootId::new(kr_ipc::new_uuid()),
                reason: "depth".to_owned(),
            },
        );
        module
            .take_automation(&journal)
            .await
            .expect("the records are read");
        let decided = decisions(&module);
        assert_eq!(
            decided.len(),
            2,
            "a pause and a stopped chain are in the inbox"
        );
        assert!(
            decided.iter().all(|item| item.0.is_some()),
            "the certification decided both: {decided:?}"
        );
        assert_eq!(waiting(&module), None, "and neither waits for a time");

        record_in_the_journal(
            &journal,
            &JournalEventKind::WorkflowResumed {
                workflow_id,
                revision: 1,
            },
        );
        module
            .take_automation(&journal)
            .await
            .expect("the record is read");
        assert!(
            decisions(&module).iter().all(|item| item.0.is_some()),
            "what the end of the pause left is decided"
        );
        assert_eq!(waiting(&module), None, "and nothing waits for a time");
    }

    /// The certification of the workflow journal's records decides what an environment item is owed
    /// under the privacy state the daemon publishes, and stamps it. The control: a module attached
    /// no state stamps nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_environment_s_certification_stamps_what_it_decides_with_the_privacy_state() {
        for attached in [true, false] {
            let temp = kr_ipc::testing::TempHost::create();
            let module = self::module(&temp);
            let (state, stamp) = private_in_generation_three();
            if attached {
                module.attach_privacy(state);
            }
            let reading = module.reading();
            module
                .store()
                .expect("the store")
                .rebuild(
                    &[SourceEvent::new(
                        kr_attention::EventCursor::new(AttentionSource::Automation, 1),
                        TimestampMs::new(kr_ipc::now_ms().get()),
                        EventKind::AutomationPaused {
                            subject: kr_protocol::attention::AttentionAutomationSubject::Workflow {
                                workflow_id: kr_protocol::ids::WorkflowId::new(kr_ipc::new_uuid()),
                                revision: U64::new(1),
                            },
                            reason: "max_concurrent_runs".to_owned(),
                            grant_id: None,
                        },
                    )],
                    reading,
                )
                .expect("the store reads the record");
            let undecided = decisions(&module);
            assert_eq!(undecided.len(), 1, "one item");
            assert_eq!(undecided[0].0, None, "reading a record decides nothing");
            module
                .certify_environment(kr_ipc::clock::boot_elapsed_ms())
                .expect("the certification is recorded");
            let decided = decisions(&module);
            assert!(decided[0].0.is_some(), "the certification decided it");
            assert_eq!(
                decided[0].1,
                attached.then_some(stamp),
                "attached {attached}"
            );
        }
    }

    /// A reach whose answer to "was the closure unaccounted for" is held until the test lets it go,
    /// and which says when it was asked.
    struct Gated {
        asked: Arc<AtomicBool>,
        gate: Arc<tokio::sync::Notify>,
    }

    impl Reach for Gated {
        fn connect<'a>(
            &'a self,
            _worker: &'a KnownWorker,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BoundLink>> + Send + 'a>>
        {
            Box::pin(async { Err(ControllerError::supervision("this test connects nothing")) })
        }

        fn unaccounted<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            let (asked, gate) = (Arc::clone(&self.asked), Arc::clone(&self.gate));
            Box::pin(async move {
                asked.store(true, Ordering::SeqCst);
                gate.notified().await;
                false
            })
        }

        fn cleanup_owed<'a>(
            &'a self,
            _session_id: SessionId,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
            Box::pin(async { false })
        }

        fn closed_journal(&self, _session_id: SessionId) -> ClosedJournal {
            ClosedJournal::Unreadable
        }

        fn output_floor(&self, _session_id: SessionId) -> Option<u64> {
            None
        }
    }

    /// A request an environment record raises about a session is held from the moment the daemon
    /// drops the session's link, not from the moment the closure is recorded after the question
    /// whether it was accounted for has been answered, and it goes with the session once the
    /// session is finished. The control: the same request is offered before the closure begins.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_naming_a_session_is_held_while_the_closure_waits_to_be_accounted_for() {
        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let named = SessionId::new(kr_ipc::new_uuid());
        module
            .observe(&[SourceEvent::new(
                kr_attention::EventCursor::new(AttentionSource::Receipts, 1),
                TimestampMs::new(kr_ipc::now_ms().get()),
                EventKind::ApprovalRequested {
                    request_id: kr_protocol::ids::ApprovalRequestId::new("req-1")
                        .expect("an identifier"),
                    session_id: named,
                    summary: String::new(),
                },
            )])
            .expect("the store records the approval");
        let _worker = linked(&temp, 3, &module, named).await;
        offered_for(&module, "before the closure begins", true);

        let asked = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(tokio::sync::Notify::new());
        let reach = Arc::new(Gated {
            asked: Arc::clone(&asked),
            gate: Arc::clone(&gate),
        });
        let closing = {
            let (module, reach) = (Arc::clone(&module), Arc::clone(&reach));
            tokio::spawn(async move { module.session_closed(&*reach, named).await })
        };
        while !asked.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
        offered_for(
            &module,
            "while the closure waits to be accounted for",
            false,
        );
        gate.notify_one();
        closing.await.expect("the closure ends");
        let left = module
            .take_for_delivery(|store, _| {
                store
                    .engine()
                    .map(|engine| engine.items().count())
                    .expect("the store is this owner's")
            })
            .expect("the store is taken");
        assert_eq!(
            left, 0,
            "the session's ending ended the request, which is why it was held"
        );
    }

    /// A session an item was raised from and which the host does not read does not hold back a
    /// request that merely names it: the two are held for different reasons, so a request about a
    /// session this host never held is still offered while an item raised from that session waits.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_item_raised_from_an_unread_session_does_not_hold_back_a_request_naming_it() {
        use kr_protocol::attention::AttentionRule;

        let temp = kr_ipc::testing::TempHost::create();
        let module = self::module(&temp);
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let observed = |origin: kr_attention::EventCursor, kind: EventKind| {
            SourceEvent::new(origin, TimestampMs::new(kr_ipc::now_ms().get()), kind)
        };
        module
            .observe(&[
                observed(
                    kr_attention::EventCursor::in_session(session_id, AttentionSource::Receipts, 1),
                    EventKind::CommandCompleted {
                        session_id,
                        command: "make".to_owned(),
                        exit_code: 2,
                    },
                ),
                observed(
                    kr_attention::EventCursor::new(AttentionSource::Receipts, 1),
                    EventKind::ApprovalRequested {
                        request_id: kr_protocol::ids::ApprovalRequestId::new("req-1")
                            .expect("an identifier"),
                        session_id,
                        summary: String::new(),
                    },
                ),
            ])
            .expect("the store records both");
        let offered = module
            .take_for_delivery(|store, offer| {
                store
                    .engine()
                    .expect("the store is this owner's")
                    .items()
                    .map(|item| (item.rule, offer(item)))
                    .collect::<Vec<_>>()
            })
            .expect("the store is taken");
        assert!(
            offered
                .iter()
                .any(|(rule, offered)| *rule == AttentionRule::PendingApproval && *offered),
            "the request naming the session is offered: {offered:?}"
        );
        assert!(
            offered
                .iter()
                .all(|(rule, offered)| *rule == AttentionRule::PendingApproval || !offered),
            "the item raised from the unread session is held back: {offered:?}"
        );
    }
}
