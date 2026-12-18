//! The session: one pseudo-terminal, one root shell, and the state every attachment reads.
//!
//! Everything mutable about a session lives in [`Session`] and changes through its methods, one at
//! a time. Ownership changes, resize operations and output cursors therefore share one order, which
//! is what section 8 requires and what makes a cursor mean the same thing to every attachment.
//!
//! # Closure
//!
//! `session.close` is not a request to exit; it is a state. It sets `closing` atomically, stops
//! accepting input, asks the owned process group to stop, and allows five seconds before forcing
//! the remainder. Output drains for up to two more seconds so the last lines are not lost. The
//! caller's acceptance is returned before any of that, because the caller may itself be inside the
//! process group about to be signalled.
//!
//! Storage failure never blocks a stop. If the journal is unavailable the closure proceeds on the
//! worker's current in-memory authority and identities, and the reply says `durability=volatile`
//! rather than pretending it was recorded.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_protocol::attachment::{
    AttachmentCapability, AttachmentSummary, GeometryState, SessionAttachParams,
    SessionAttachResult, SessionDetachResult, TerminalPresentationMode,
};
use kr_protocol::identity::{DesktopBinding, WorkerProfile};
use kr_protocol::ids::{
    AttachmentId, ConnectionId, DeviceId, EnvironmentId, GrantId, PendingResourceId, SessionEpoch,
    SessionId, StreamCursor,
};
use kr_protocol::input::{InputAcquireResult, InputBarrier, InputLeaseState};
use kr_protocol::projection::ProjectionResetReason;
use kr_protocol::recovery::{EventsSnapshotResult, HistoryPageResult, ResyncReason};
use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, U64};
use kr_protocol::session::{
    ApplicationState, CLOSURE_BUDGET_BYTES, ClosureReason, ClosureRecord, Dimensions, Durability,
    OwnershipCoverage, SessionState, SessionSummary, ShellMode,
};

use crate::attachments::AttachmentTable;
use crate::error::{Result, WorkerError};
use crate::history::{OutputHistory, SpoolLayout};
use crate::input_domain::{
    Accepted, Applied, FenceGuard, FenceView, InputDomain, InputShared, PasteAccepted,
};
use crate::input_room::Delivered;
use crate::journal::{Journal, Kept};
use crate::output::{EffectOutcome, OutputHub, OutputStream, OwedEffect};
use crate::ownership::OwnedProcesses;
use crate::paste_path::PastePath;
use crate::pty::{Pty, RootShell, ShellCommand, ShellExit};
use kr_term::sideeffect::{SideEffect, SideEffectDestination, SideEffectKind};

/// What section 7 tells a caller whose attachment this host cannot name.
pub const DETACH_HINT: &str = "Use kr detach --attachment <id> to detach";

/// What a caller presenting no usable capability is told.
const STALE_TOKEN: &str = "the capability this caller presented is not one this session's current \
                           line holds, so the attachment it would detach is not established; \
                           Use kr detach --attachment <id> to detach";

/// How long an owned process group has to stop before it is forced.
pub const GRACE_PERIOD: Duration = Duration::from_secs(5);

/// How long the terminal is read after the processes have stopped.
///
/// It bounds the reading, not the delivery: what was read by the end of it reaches every
/// attachment before the closure, however long ingesting it takes.
pub const DRAIN_PERIOD: Duration = Duration::from_secs(2);

/// Everything a worker needs to bring one session up.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// The session identity.
    pub session_id: SessionId,
    /// The epoch. Fixed at 1 in this version.
    pub session_epoch: SessionEpoch,
    /// The environment that owns it.
    pub environment_id: EnvironmentId,
    /// The local alias.
    pub display_number: kr_protocol::session::DisplayNumber,
    /// The root shell to launch.
    pub shell: ShellCommand,
    /// How the shell is integrated.
    pub shell_mode: ShellMode,
    /// How this session starts its root shell and what may be launched inside it.
    pub launch_profile: kr_protocol::session::LaunchProfile,
    /// How long the execution context lasts.
    pub worker_profile: WorkerProfile,
    /// The login session a desktop-bound worker is tied to.
    pub desktop: DesktopBinding,
    /// The starting geometry.
    pub dimensions: Dimensions,
    /// The private journal, or `None` for a session whose receipts are not retained on disk.
    pub journal_path: Option<std::path::PathBuf>,
    /// The output spool directory.
    pub spool_directory: Option<std::path::PathBuf>,
    /// The worker's own private endpoint, as a child process would reach it.
    ///
    /// It is what a worker-owned backend is: an owner-only socket this session answers on. A
    /// session opened without one establishes no backend, which is what a test harness with no
    /// listener of its own gets.
    pub worker_endpoint: Option<String>,
    /// The bound on one attachment's queued output.
    pub send_queue_bytes: usize,
    /// The resident output cache.
    pub resident_bytes: usize,
    /// The clocks the session's time contract reads, and the host's clock floor it publishes its
    /// readings in and decides every copy of authority's UTC deadline from.
    ///
    /// The worker binary maps the environment's floor here; a session with none refuses every
    /// copy that carries a UTC deadline ([`crate::action::time::TimeContract::check_utc_deadline`]).
    pub time: crate::action::time::TimeSources,
}

/// What a session a workflow started is held to at the moment its root process is created.
#[derive(Clone, Debug, Default)]
pub struct StartTerms {
    /// The root is a command the host started the session to run, which the session says from its
    /// first summary on, and which runs only in a directory that is there.
    pub root_is_command: bool,
    /// The moment on the machine's continuous clock after which the process is not created.
    pub not_after_boot_ms: Option<u64>,
    /// The identities of the directory the root is to start in and of every directory above it,
    /// nearest first, as the host read them, when the start is held to them: the directory is
    /// opened, the chain of what was opened must be this one, and the root starts in what was
    /// opened and never in another directory.
    pub expected_start: Option<Vec<kr_transfer::ObjectIdentity>>,
}

impl StartTerms {
    /// Whether the process of `command` may be created now.
    ///
    /// The directory is checked first and the clock read last, so what the check itself took is
    /// part of the time the moment is held to.
    fn admits(
        &self,
        command: &ShellCommand,
        directory_is_there: impl FnOnce(&std::path::Path) -> bool,
        now_boot_ms: impl FnOnce() -> u64,
    ) -> Result<()> {
        // A shell started in a directory that is not there is started in the account's home
        // directory instead, which would run the command somewhere nobody chose.
        if self.root_is_command && !directory_is_there(std::path::Path::new(&command.cwd)) {
            return Err(WorkerError::InvalidArgument(
                "the directory this command runs in is not there".to_owned(),
            ));
        }
        if let Some(not_after_boot_ms) = self.not_after_boot_ms
            && now_boot_ms() >= not_after_boot_ms
        {
            return Err(WorkerError::PermissionDenied {
                detail: "the moment the daemon accepted this session's start for passed before \
                         its process could be created"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

/// What a close request produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseAcceptance {
    /// The state at the moment of the reply.
    pub state: SessionState,
    /// Whether the closure is being recorded durably.
    pub durability: Durability,
    /// The final record, when closure has already finished.
    pub closure: Option<ClosureRecord>,
    /// True when this request began the closure rather than joining one already running.
    pub initiated: bool,
}

/// One thing a batch of output has for the attachments, in the order the application produced it.
enum Piece {
    /// A span of the raw stream a terminal may take unchanged, and the cursor it starts at.
    Span(crate::projection::DirectSpan),
    /// A side effect for the attachment holding the input lease.
    Effect(OwedEffect),
}

impl Piece {
    /// Where this piece sorts: by the cursor it began at, and a span before an effect at the same
    /// cursor.
    fn order(&self) -> (u64, bool) {
        match self {
            Self::Span(span) => (span.cursor, false),
            Self::Effect(owed) => (owed.effect.at, true),
        }
    }
}

/// The side effects one delivery kept as host events instead of sending, by why.
///
/// They are recorded together, in the order the application caused them, whichever way each was
/// kept.
#[derive(Default)]
struct Unrecorded {
    /// Effects with no destination, or whose destination could not take them.
    undelivered: Vec<Arc<SideEffect>>,
    /// Clipboard writes whose destination's terminal takes none.
    declined: Vec<Arc<SideEffect>>,
}

/// What ending a lease established, read on the boundary the writer shares.
///
/// Both answers have to be taken there and taken together: the bytes the ending lease handed over
/// and the writer has not written, and whether the writer was holding a paste of that lease's open.
/// Reading either one outside the boundary, or after the fence, reads an answer about a different
/// moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LeaseEnded {
    /// Bytes that lease had queued and the writer had not written.
    pub(crate) left: u64,
    /// The lease whose delivered paste was open, as one more than its epoch; zero for none.
    pub(crate) paste_open_for: u64,
    /// The lease whose open paste the writer ended when it dropped a batch of that lease, as one
    /// more than its epoch; zero for none.
    pub(crate) paste_ended_for: u64,
}

/// What a lease the host ended by itself left behind, waiting to be reported.
///
/// Section 8 requires an interrupted paste and the input that never arrived to be reported. A
/// takeover has an answer to report them in; a release the host performed on its own does not, so
/// they are carried until the next acquire and reported with its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interrupted {
    /// Bytes that were accepted and never reached the application.
    pub bytes: u64,
    /// Whether a paste the application was inside was closed on its way out.
    pub closed_open_paste: bool,
}

/// The screen one attachment joins on.
///
/// Only a terminal the session's own size that can take the stream has one here. A projected
/// client holds the canonical grid as state and draws it itself, and its screen is queued through
/// its own subscription so that it is charged to that subscriber's bound.
#[derive(Clone, Debug, Default)]
pub struct Joined {
    /// The cursor the screen was taken at. Live output continues from here.
    pub cursor: u64,
    /// The bytes that put a terminal into the session's state.
    ///
    /// Empty for a projected attachment: its screen is state rather than bytes, and it is queued
    /// through its own subscription by [`Session::install_projection`].
    pub bytes: Vec<u8>,
}

/// Whose authority an attachment made under a grant was admitted on: the grant its caller acted
/// under and the paired device it came from, each when the caller carried one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrantedBy {
    /// The grant the daemon decided the attach under.
    pub grant_id: Option<GrantId>,
    /// The paired device the attach came from.
    pub device_id: Option<DeviceId>,
}

/// Whose input lease the worker's fence of granted input takes.
#[derive(Clone, Copy, Debug)]
pub enum GrantedInput<'a> {
    /// The one lease whose authority ended, a grant that ran out: the attachment, and the epoch of
    /// the lease its refused keystroke named. The attachment may hold a newer lease by the time
    /// this is carried out, under authority that has not run out, and that one is not this one's.
    Lease {
        /// The attachment whose authority ran out.
        attachment_id: AttachmentId,
        /// The lease epoch the refused keystroke carried.
        epoch: u64,
    },
    /// The callers a revision's reach names, or every caller under a grant for the reach that
    /// names the whole host.
    Within(&'a kr_protocol::worker::RevisionReach),
}

/// What a view whose subscription came with a grant's history scope keeps about the broker's
/// resources, so every transition after its snapshot is decided the way the snapshot was.
#[derive(Debug)]
struct ScopedResources {
    /// The connection whose subscription this is.
    connection: ConnectionId,
    /// Whether this is the subscription its connection is delivering now.
    ///
    /// A connection delivers one subscription at a time, and a fresh snapshot on it is about that
    /// one. An earlier subscription of the connection keeps its own decisions until its delivery
    /// has stopped, because what it still has queued is still judged.
    current: bool,
    /// The filter its snapshot was taken through, which decides every later transition too.
    filter: crate::history_filter::HistoryFilter,
    /// The run of the broker's stream its snapshot's position belongs to.
    generation: u64,
    /// Its snapshot's position. A transition at or below it is already in the snapshot.
    cursor: u64,
    /// Every resource it has been shown that has not ended.
    shown: BTreeSet<PendingResourceId>,
}

impl ScopedResources {
    /// Decides whether one transition reaches this view, and keeps what it has been shown current.
    ///
    /// A transition the snapshot covers is dropped before anything else is asked, whatever it
    /// says: judged on its own, the pending state of a named approval that ended before the view
    /// subscribed would pass. After the snapshot, a transition reaches the view when its resource
    /// is one the view was shown, so the end of what it was shown reaches it, or when the filter
    /// admits the resource as the broker holds it now, which adds it to what the view was shown. A
    /// resource the broker could not read is admitted by nothing but having been shown. A
    /// transition of another run of the stream cannot be placed against this snapshot at all: the
    /// filter alone decides it, and what the view was shown is neither consulted nor changed.
    fn admits(
        &mut self,
        event: &kr_protocol::projection::AgentResourceEvent,
        resource: Option<&kr_protocol::gateway::PendingResource>,
    ) -> bool {
        let admitted = |filter: &crate::history_filter::HistoryFilter| {
            resource.is_some_and(|resource| {
                filter
                    .admit_resource(
                        resource.kind,
                        event.resource_id,
                        resource.recorded_at.get(),
                        event.state,
                    )
                    .is_ok()
            })
        };
        if event.stream_generation.get() != self.generation {
            return admitted(&self.filter);
        }
        if event.sequence.get() <= self.cursor {
            return false;
        }
        if !self.shown.contains(&event.resource_id) && !admitted(&self.filter) {
            return false;
        }
        if event.state.is_terminal() {
            self.shown.remove(&event.resource_id);
        } else {
            self.shown.insert(event.resource_id);
        }
        true
    }
}

/// The longest the request that makes room for a program waits for the record that says one was
/// started to be written: the writer's own wait for the journal, and a margin.
const EXTERNAL_RECORD_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Waits until `deadline` for the writer's answer to the record that says a program was started,
/// and says whether the record is on disk in time.
///
/// An answer that is read after the deadline is not taken: the request is bounded, so what kept
/// this thread from reading the answer sooner is not a reason to make a program after the bound.
/// The line the record holds then stands with no program after it, as it does when the wait ends
/// with no answer.
fn record_is_on_disk(
    mut written: tokio::sync::oneshot::Receiver<bool>,
    deadline: std::time::Instant,
) -> bool {
    loop {
        match written.try_recv() {
            Ok(answer) => break answer && std::time::Instant::now() < deadline,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                if std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(_) => break false,
        }
    }
}

/// One live session.
pub struct Session {
    config: SessionConfig,
    pty: Pty,
    shell: Option<RootShell>,
    attachments: AttachmentTable,
    /// What a keystroke, and the recogniser's timer, touch: the lease, the recogniser, the queue for
    /// the terminal, the root editor's machine and the lifecycle's answer to whether input is accepted.
    ///
    /// Behind a lock of its own, which is taken after this session and never before it, so that what
    /// holds the session for as long as a disk call takes does not hold a keystroke.
    input: Arc<InputShared>,
    /// The session's summary as it was last published, which a read that cannot take this session
    /// answers from.
    published: Arc<crate::published::PublishedSummary>,
    history: OutputHistory,
    /// A delayed private batch or an unfinished sequence can reach the grid after release.
    grid_fenced: bool,
    // Recovered stores support reads and maintenance, never another root or output stream.
    recovered: bool,
    hub: OutputHub,
    journal: Option<Journal>,
    prepared_service: Option<crate::service::PreparedService>,
    /// What this session's own privacy cleanup still owes.
    ///
    /// Two obligations, kept apart because they are cleared by different work: a spool file this
    /// host could not unlink is not settled by a redaction that worked, and a redaction the store
    /// refused is not settled by a spool that emptied. Each is retried on the host's own
    /// maintenance tick and cleared only by its own success. Reconciliation is not complete while
    /// either is set.
    privacy_cleanup: PrivacyCleanup,
    /// Whether the last output retention pass applied the age bound, which decides what its
    /// reason, or the lack of one, says about a reason an earlier pass left.
    output_age_applied: bool,
    /// Privacy mode's durable state: the generation, and whether it is on.
    ///
    /// It is read back from the journal when the session opens, because the generation is what
    /// makes a late result decidable across a restart: work admitted before privacy mode was
    /// enabled comes back after it, and a host that had forgotten which generation was in force
    /// could not tell that answer from one it had asked for.
    privacy: crate::privacy::PrivacyMode,
    /// What this session was doing, as the control daemon's descriptions read it.
    ///
    /// Recorded into from the places this session decides something happened, and nothing a
    /// keystroke, a resize or a terminal query reaches. Privacy mode stops it and clears it with
    /// the other subsystems' fences.
    description_facts: crate::description_facts::DescriptionFacts,
    /// Where this session's terminal output is offered to the components that observe it, once a
    /// worker has given it one.
    observation: Option<Arc<crate::broker::observation::ObservationLane>>,
    /// The durability condition this session publishes.
    ///
    /// It is the journal's own seam when there is a journal, and a seam of this session's own,
    /// already faulted, when there is not: a session with no durable store is in exactly the
    /// condition section 24 describes, and saying so is what fences rich work.
    health: Arc<crate::persistence::fault::JournalHealth>,
    /// The one time contract every expiry in this session is decided by.
    ///
    /// Retention is the consumer that exists today: section 9 stops expiry-based collection while
    /// the wall clock cannot be proved, and this is what answers that. A signed object that
    /// outlives a reboot is the other consumer, and no store holds one yet.
    time: Arc<crate::action::time::TimeContract>,
    closure: Option<ClosureRecord>,
    closing_reason: Option<ClosureReason>,
    created_at_ms: TimestampMs,
    /// Where the variables the root shell is started with came from, which the worker that built
    /// them says before it starts the shell.
    environment_sources: Option<kr_protocol::session::SessionEnvironmentSources>,
    /// What the root process is, where it is not an interactive shell: a command the host
    /// started the session to run.
    root: Option<kr_protocol::session::SessionRoot>,
    /// The name of the application in the session's foreground, where the worker was told one.
    application: Option<String>,
    /// What a session a workflow started is held to at the moment its process is created.
    start_terms: StartTerms,
    owned: Option<OwnedProcesses>,
    /// Writes what the session owns to the journal, off this session's lock, where the journal is
    /// a file.
    owned_writer: Option<crate::owned_writer::OwnedWriter>,
    root_exit: Option<ShellExit>,
    /// The desktop this session is bound to, where it is bound to one.
    ///
    /// A desktop-bound session belongs to one graphical login and closes with `desktop_lost` when
    /// that login ends. The watch is what answers the question, and it answers it from a recorded
    /// process identity rather than from this worker's own environment, which cannot change.
    desktop: crate::desktop::Watch,
    /// The canonical grid. Every byte the terminal produces passes through it.
    engine: crate::projection::TerminalEngine,
    /// The backends an integrated invocation is given before it runs, where the worker set them up.
    command_backends: Option<Arc<crate::broker::commands::CommandBackends>>,
    /// What the registered root integration is, recorded whole for diagnostics.
    root_integration: Option<kr_shell_integration::host::handshake::Registration>,
    /// The command blocks the private hooks have reported, oldest first, while this session keeps
    /// content: privacy mode removes them and keeps none.
    command_records: crate::command_records::CommandRecords,
    /// The agent turns that ended and the commands that failed, waiting for the journal to take
    /// them.
    notices: Arc<crate::notices::SessionNotices>,
    /// The order clock a command that failed is stamped from, once the worker's service has handed
    /// it over. A session that no service owns has none, and what it queues holds no stamp.
    order_clock: Option<crate::production::OrderClock>,
    /// The agents whose records end with the session, once the worker's service has handed them
    /// over. A session that no service owns holds none.
    agents: Option<Arc<crate::signals::Agents>>,
    /// The bypass each executable was answered with in the latest prompt generation that asked.
    ///
    /// A program the integrated route did not launch is adopted with the reason the shell ran it
    /// as typed, where the session gave one. Only the latest generation is kept: a program running
    /// now was started by the line being run now.
    answered: Answered,
    /// What tells the supervision and the adoption watch that a process can have started here.
    ///
    /// The runtime marks it for the input this session accepts and the output it produces, and the
    /// session itself for a command the shell's integration reports starting.
    activity: Arc<crate::lifecycle::Activity>,
    /// How long the supervision lets this session go between observations of what it owns while
    /// nothing is happening in it.
    idle_sweep: std::time::Duration,
    /// When the terminal's foreground has been read, for this host's own tests.
    #[cfg(feature = "testing")]
    foreground_reads: std::sync::Mutex<Vec<std::time::Instant>>,
    /// When the first request to stop was made, for this host's own tests.
    #[cfg(feature = "testing")]
    stop_requested: Option<std::time::Instant>,
    /// Where the removal of an attachment that the root editor's own gesture asked for waits before
    /// it begins, for this host's own tests: the end that says the removal has arrived, and the end
    /// that lets it go on.
    #[cfg(feature = "testing")]
    before_a_removal: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    /// Where this host's own tests hold the session in the part of a close that follows its
    /// admission, which is where the calls of the close that can wait for a disk are. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    close_tail_stall: crate::testing::Stall,
    /// The session's live agent instances, and how many announcements it has made about them.
    agent_instances: AgentInstances,
    /// Why the last interrupt this session tried did not reach the foreground group.
    interrupt_failed: Option<String>,
    /// The output cursor and the projection generation at which terminals kept on a projection by
    /// their screen were last asked whether a screen drawn now would carry everything.
    reconsidered_at: (u64, u64),
    /// How much of the screen each attachment's caller may be shown.
    ///
    /// Section 10's live-screen exception is the currently visible screen and never the buffer
    /// that is not showing, so a caller whose authority is that exception is drawn the active
    /// buffer alone. It is recorded per attachment because every repaint asks the same question
    /// and the caller is not there to be asked again.
    content_scopes: std::collections::BTreeMap<AttachmentId, crate::render::Scope>,
    /// What each view held to a grant's history scope has been shown of the broker's resources.
    ///
    /// Section 10: without a named scope, a pending-resource snapshot cannot bypass the history
    /// filter, and neither can the transitions that follow it. A view whose subscription came
    /// with no scope is not here and is told every transition.
    resource_views: BTreeMap<AttachmentId, ScopedResources>,
    /// The moment each attachment's first subscription held to a scope began.
    ///
    /// A live view reaches what is recorded from then on, and a later subscription or a fresh
    /// snapshot of the same attachment keeps that moment, so replacing a subscription never moves
    /// what the view reaches. It goes with the attachment.
    live_views: BTreeMap<AttachmentId, u64>,
    /// The attachments the host would serve directly and is holding in projected mode.
    ///
    /// Section 8: a transition into live byte forwarding must use a parser-ground boundary with no
    /// incomplete UTF-8 scalar and no incomplete control sequence, and if none is available within
    /// 250 ms the attachment stays projected until one is. Output does not stop for the handoff, so
    /// the wait is recorded here and the attachment is served a projection meanwhile. It never
    /// starts forwarding the middle of an escape sequence.
    forwarding_held:
        std::collections::BTreeMap<AttachmentId, kr_term::snapshot::LiveForwardingHandoff>,
    /// The screen each projected attachment holds, so its next update continues from it.
    ///
    /// Section 8 forbids redrawing ordinary output after every batch. A projected attachment is
    /// therefore installed once and then sent one bounded update per batch, and this is what makes
    /// that possible: an update names the base it continues from, and the base is what the client
    /// was last actually sent.
    projections: crate::snapshot::Bases,
    /// Where the output ingest writes down the spans of its work, for the input measurement.
    trace: crate::trace::Shared,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Session")
            .field("session_id", &self.config.session_id)
            .field("state", &self.input.try_state())
            .field("attachments", &self.attachments.len())
            .field("cursor", &self.history.next_cursor())
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Opens stores for recovery or prepares a new session when neither store exists.
    /// A recovered session cannot launch a shell or accept terminal output.
    ///
    /// # Errors
    ///
    /// Returns an error when the terminal cannot be created. A journal that cannot be opened is
    /// recorded rather than fatal: an authorised stop must still work without one.
    pub fn open(config: SessionConfig) -> Result<Self> {
        Self::open_with(config, Self::native_backend(), None)
    }

    pub(crate) fn create(config: SessionConfig) -> Result<Self> {
        Self::open_with(config, Self::native_backend(), Some(0))
    }

    pub(crate) fn open_for_launch(
        config: SessionConfig,
        launch: &kr_protocol::worker::PrivacyLaunch,
    ) -> Result<Self> {
        // An enabling still goes through the full transition before the shell starts.
        let generation = if launch.enabled {
            0
        } else {
            launch.generation.get()
        };
        Self::open_with(config, Self::native_backend(), Some(generation))
    }

    fn native_backend() -> kr_term::policy::Backend {
        if cfg!(windows) {
            kr_term::policy::Backend::ConPty
        } else {
            kr_term::policy::Backend::UnixPty
        }
    }

    /// As [`Self::open`], for a session whose terminal engine follows the policy of `backend`.
    ///
    /// A test on one platform runs the other platform's input branch with it: the engine records
    /// the pseudo-console's request for key records, and the worker spells a client's key records
    /// as that backend asked. Nothing else about the session changes.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::open`] returns.
    #[cfg(feature = "testing")]
    pub fn open_for_backend(
        config: SessionConfig,
        backend: kr_term::policy::Backend,
    ) -> Result<Self> {
        Self::open_with(config, backend, None)
    }

    /// Writes a fixture to an exclusively created journal before migration and the first read.
    ///
    /// # Errors
    ///
    /// Refuses an existing store or an unavailable journal.
    #[cfg(any(test, feature = "testing"))]
    pub fn open_with_initial_journal(
        config: SessionConfig,
        prepare: impl FnOnce(&std::path::Path),
    ) -> Result<Self> {
        if config.journal_path.is_none() {
            return Err(WorkerError::InvalidArgument(
                "the fixture needs a journal path".to_owned(),
            ));
        }
        Self::open_stores(
            config,
            Self::native_backend(),
            Some(0),
            Some(Box::new(prepare)),
        )
    }

    fn open_with(
        config: SessionConfig,
        backend: kr_term::policy::Backend,
        launch_generation: Option<u64>,
    ) -> Result<Self> {
        Self::open_stores(
            config,
            backend,
            launch_generation,
            #[cfg(any(test, feature = "testing"))]
            None,
        )
    }

    fn open_stores(
        mut config: SessionConfig,
        backend: kr_term::policy::Backend,
        launch_generation: Option<u64>,
        #[cfg(any(test, feature = "testing"))] prepare: Option<crate::journal::InitialJournal<'_>>,
    ) -> Result<Self> {
        // The creation geometry is admitted here rather than only inside the terminal, so a
        // request that breaks more than one of section 8's three constraints is told about all of
        // them at once instead of one refusal at a time.
        crate::attachments::admit(config.dimensions)?;
        #[cfg(not(any(test, feature = "testing")))]
        if launch_generation.is_some()
            && (config.journal_path.is_none() || config.spool_directory.is_none())
        {
            return Err(WorkerError::JournalUnavailable {
                detail: "a new session needs a journal and an output spool".to_owned(),
            });
        }
        let existing_journal = config
            .journal_path
            .as_deref()
            .map(Journal::occupied)
            .transpose()?
            .unwrap_or(false);
        if launch_generation.is_some() && existing_journal {
            return Err(WorkerError::PreconditionFailed {
                detail: "the session journal already exists".to_owned(),
            });
        }
        let times = config
            .spool_directory
            .as_deref()
            .and_then(kr_ipc::paths::output_times_beside);
        let existing_times = times
            .as_deref()
            .map(crate::output_times::occupied)
            .transpose()?
            .unwrap_or(false);
        if launch_generation.is_some() && existing_times {
            return Err(WorkerError::PreconditionFailed {
                detail: "the session already has an output time index".to_owned(),
            });
        }
        let pty = Pty::open(config.dimensions)?;
        let mut engine = crate::projection::TerminalEngine::for_backend(
            config.dimensions,
            Arc::clone(&config.time.continuous),
            backend,
        )?;
        let (mut history, new_spool) = match config.spool_directory.as_ref() {
            Some(directory) => {
                let (history, created) = if launch_generation.is_some() {
                    (
                        OutputHistory::create_spool(
                            config.resident_bytes,
                            directory.clone(),
                            SpoolLayout::DEFAULT,
                        )?,
                        true,
                    )
                } else {
                    OutputHistory::open_spool(
                        config.resident_bytes,
                        directory.clone(),
                        SpoolLayout::DEFAULT,
                    )?
                };
                // A spool where an environment keeps one has its time index beside it.
                let history = match times {
                    Some(times) => history.with_time_index(times),
                    None => history,
                };
                (history, created)
            }
            None => (OutputHistory::in_memory(config.resident_bytes), true),
        };
        let boot_identity = kr_ipc::identity::boot_identity().map_err(|error| {
            WorkerError::ResourceUnavailable {
                detail: error.to_string(),
            }
        })?;
        let recovered = existing_journal || existing_times || !new_spool;
        #[cfg(any(test, feature = "testing"))]
        let require_fixture = prepare.is_some();
        let opened = if recovered {
            match config.journal_path.as_deref() {
                Some(path) => Journal::open_existing(path),
                None => Err(WorkerError::JournalUnavailable {
                    detail: "no journal for the existing output spool".to_owned(),
                }),
            }
        } else {
            Journal::for_launch(
                config.journal_path.as_deref(),
                launch_generation.unwrap_or(0),
                #[cfg(any(test, feature = "testing"))]
                prepare,
            )
        };
        let (mut journal, mut journal_failure) = match opened {
            Ok(journal) => (Some(journal), None),
            #[cfg(any(test, feature = "testing"))]
            Err(error) if require_fixture => return Err(error),
            Err(error) if launch_generation.is_some() => return Err(error),
            Err(error @ WorkerError::PreconditionFailed { .. }) => return Err(error),
            Err(error) => (None, Some(error.to_string())),
        };
        // The host time contract, over this machine's own clocks and its own time service, built
        // from what the host wrote down before it restarted. The trust, the furthest reading it
        // could prove and the objects it had already expired are what a restarted host cannot
        // work out again, so they are read back before anything expiry-dependent is served.
        //
        // A recorded state that cannot be read is not the same as nothing recorded. Nothing
        // recorded is a host with no history, and its own time service decides; this is a host
        // whose history is unreadable, and the only safe reading of that is a clock it cannot
        // prove. Fresh actions bounded by this boot's continuous clock keep working either way.
        //
        // The configured time authority is empty until a host configuration carries one, and an
        // empty name is a host with none: no automatic retrust qualifies, and the owner's explicit
        // one is the only route left. That is the conservative reading of section 9's "configured
        // host time authority" rather than accepting whatever calls itself one.
        let recorded = match journal.as_ref().map(Journal::read_host_time) {
            Some(Ok(recorded)) => recorded,
            Some(Err(error)) => {
                journal_failure.get_or_insert_with(|| error.to_string());
                Some(kr_protocol::action::HostTimeState {
                    checkpoint: kr_protocol::scalars::Nullable::null(),
                    trust: kr_protocol::action::WallClockTrust::Unresolved,
                    owner_confirmed: false,
                    proven: kr_protocol::scalars::Nullable::null(),
                    tombstones: Vec::new(),
                })
            }
            None => None,
        };
        let time = Arc::new(crate::action::time::TimeContract::restore(
            boot_identity,
            String::new(),
            config.time.clone(),
            recorded,
        ));
        if let Some(journal) = journal.as_mut() {
            // Recovery, in the order section 9 gives it. The clocks are looked at first, because
            // everything after it depends on what they say: a dispatch marker with no
            // authoritative answer is unresolvable from here, so it becomes unknown and is never
            // dispatched again; an accepted intent with no marker is rejected, because the
            // freshness it was admitted under cannot be proved after a restart. A failure here is
            // recorded rather than swallowed: a journal that could not be recovered is one whose
            // receipts do not say what happened.
            //
            // Retention is not part of recovery. It is maintenance, it runs on the host's own
            // cadence while it serves, and running it here as well would only mean collecting
            // against a clock that had just been read for the first time.
            time.observe();
            let (state, generation) = time.durable_state();
            let recovery = journal
                .resolve_unfinished_dispatches(kr_ipc::now_ms())
                .and_then(|_| journal.reject_unrevalidated_intents(kr_ipc::now_ms()))
                .and_then(|_| journal.record_host_time(&state));
            match recovery {
                Ok(()) => time.note_saved(generation),
                Err(error) => {
                    journal_failure.get_or_insert_with(|| error.to_string());
                }
            }
        }
        if launch_generation.is_some()
            && let Some(detail) = journal_failure.as_ref()
        {
            return Err(WorkerError::JournalUnavailable {
                detail: detail.clone(),
            });
        }
        let watch = crate::desktop::Watch::bind(config.worker_profile, &config.desktop);
        // What the watch settled on is what the session reports. A record that named no desktop
        // while the watch was bound to one would have the closure, the status read and the watch
        // disagreeing about which desktop this session belongs to.
        if let Some(bound) = watch.bound_binding() {
            config.desktop = bound;
        }
        let health = match journal.as_ref() {
            Some(journal) => Arc::clone(journal.health()),
            None => {
                let health = crate::persistence::fault::JournalHealth::shared();
                health.note_fault(crate::persistence::fault::JournalFault {
                    kind: crate::persistence::fault::FaultKind::Absent,
                    detail: journal_failure
                        .clone()
                        .unwrap_or_else(|| "this session has no durable journal".to_owned()),
                    observed_at_ms: kr_ipc::now_ms(),
                    durable_through: 0,
                });
                health
            }
        };
        // Even an untouched journal has a row. A missing row proves as little as a failed read.
        let recorded = journal
            .as_ref()
            .and_then(|journal| journal.read_privacy().ok().flatten());
        let unresolved = recorded.is_none();
        let privacy = recorded.map_or_else(crate::privacy::PrivacyMode::new, |recorded| {
            crate::privacy::PrivacyMode::restored(
                crate::privacy::PrivacyGeneration::new(recorded.generation),
                recorded.enabled,
            )
        });
        // The fence is part of the state, not something the enabling leaves behind in memory: a
        // session reopened with privacy mode on must not start retaining again.
        //
        // The same reading raises the readers' fence: the output the spool still holds is owed a
        // removal that the first maintenance pass makes, and until it has, or until a session that
        // cannot read its state reads that privacy mode is off, no reader is told of a byte of it.
        // To hide for a while a history that may not be private is the lesser harm.
        //
        // The receipts are fenced by the same reading and for the same time: until the removal of
        // their content has run, or the state is read as off, no reader is told of a settled
        // receipt's result or envelope. The journal is still this function's own here, so the
        // fence is up before any reader can reach it.
        //
        // The canonical grid follows the history: a session that opens under privacy mode, or that
        // cannot say, keeps none of the rows that leave its screen. It holds none yet, so nothing
        // is removed here.
        if privacy.is_enabled() || unresolved {
            history.stop_retaining();
            history.set_discard_owed(true);
            engine.set_history_kept(false);
        }
        if let Some(journal) = journal.as_mut() {
            journal.set_content_fenced(privacy.is_enabled() || unresolved);
        }
        // The same reading decides whether facts are captured: a session that cannot say privacy
        // mode is off captures none.
        let description_facts = crate::description_facts::DescriptionFacts::new(
            privacy.is_enabled() || unresolved,
            privacy.generation(),
        );
        let session = Self {
            attachments: AttachmentTable::new(config.dimensions),
            input: InputShared::new(InputDomain::new(config.session_id)),
            published: Arc::default(),
            pty,
            shell: None,
            history,
            grid_fenced: false,
            recovered,
            hub: OutputHub::new(),
            journal,
            prepared_service: None,
            privacy,
            description_facts,
            observation: None,
            privacy_cleanup: if unresolved {
                PrivacyCleanup::unresolved(
                    "this host cannot read whether privacy mode is on for this session, so it \
                     retains nothing and its cleanup is not finished",
                )
            } else if privacy.is_enabled() {
                PrivacyCleanup::reopened_under_privacy()
            } else {
                PrivacyCleanup::default()
            },
            output_age_applied: false,
            health,
            time,
            closure: None,
            closing_reason: None,
            created_at_ms: kr_ipc::now_ms(),
            environment_sources: None,
            root: None,
            application: None,
            start_terms: StartTerms::default(),
            owned: None,
            owned_writer: None,
            root_exit: None,
            content_scopes: std::collections::BTreeMap::new(),
            resource_views: BTreeMap::new(),
            live_views: BTreeMap::new(),
            // Bound before the shell starts, from the desktop the create request recorded, or
            // from the login session this worker is in where the request recorded none. A desktop
            // that has already gone by now is a session that never had one, and the watch says so
            // from the first question rather than from a change it would never see.
            desktop: watch,
            engine,
            command_backends: None,
            root_integration: None,
            command_records: crate::command_records::CommandRecords::default(),
            notices: Arc::new(crate::notices::SessionNotices::default()),
            order_clock: None,
            agents: None,
            answered: Answered::default(),
            activity: crate::lifecycle::Activity::new(),
            idle_sweep: crate::lifecycle::IDLE_SWEEP_INTERVAL,
            #[cfg(feature = "testing")]
            foreground_reads: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            stop_requested: None,
            #[cfg(feature = "testing")]
            before_a_removal: None,
            #[cfg(feature = "testing")]
            close_tail_stall: crate::testing::Stall::default(),
            agent_instances: AgentInstances::default(),
            interrupt_failed: None,
            reconsidered_at: (0, 0),
            forwarding_held: std::collections::BTreeMap::new(),
            projections: crate::snapshot::Bases::new(),
            trace: crate::trace::LockTrace::shared(),
            config,
        };
        session
            .published
            .change_privacy()
            .commit(privacy.generation());
        session.published.forget_names(privacy.generation());
        session.publish_summary();
        Ok(session)
    }

    /// Stops the next write of the session's output to its spool, for this host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) fn pause_next_spool_write(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.history.pause_next_spool_write()
    }

    /// Waits until the write of the session's output to its spool that is in flight has been made,
    /// for this host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) fn wait_for_the_spool_write(&self) {
        self.history.wait_for_the_spool_write();
    }

    /// Stops the next removal of an attachment that the root editor's own gesture asked for, in the
    /// session's carry-out and before the removal begins, for this host's own tests. The input
    /// domain is let go there, as it is between a stimulus and its removal.
    ///
    /// Returns the end that says the removal has arrived, and the end that lets it go on.
    #[cfg(feature = "testing")]
    pub fn pause_before_a_removal(
        &mut self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = std::sync::mpsc::channel();
        self.before_a_removal = Some((arrived, go));
        (watch, release)
    }

    /// Gives the session the recorder its runtime's tasks share, so the ingest's spans fall beside
    /// theirs.
    pub(crate) fn record_into(&mut self, trace: crate::trace::Shared) {
        self.trace = trace;
    }

    pub(crate) fn take_service(&mut self) -> Result<crate::service::PreparedService> {
        match self.prepared_service.take() {
            Some(prepared) => Ok(prepared),
            // Fixtures can rebind a new service to the same live terminal.
            #[cfg(any(test, feature = "testing"))]
            None => crate::service::PreparedService::open(self),
            #[cfg(not(any(test, feature = "testing")))]
            None => Err(WorkerError::PreconditionFailed {
                detail: "this session has no prepared service".to_owned(),
            }),
        }
    }

    fn check_launch_journal(&self) -> Result<()> {
        #[cfg(not(any(test, feature = "testing")))]
        if self.config.journal_path.is_none() || self.config.spool_directory.is_none() {
            return Err(WorkerError::JournalUnavailable {
                detail: "a new session needs a journal and an output spool".to_owned(),
            });
        }
        if let Some(detail) = self.journal_failure() {
            return Err(WorkerError::JournalUnavailable { detail });
        }
        let journal = self
            .journal
            .as_ref()
            .ok_or_else(|| WorkerError::JournalUnavailable {
                detail: "the session journal is unavailable".to_owned(),
            })?;
        journal.verify_launch_file()?;
        let record = journal.read_privacy()?;
        if self.privacy_unresolved()
            || !record.is_some_and(|record| {
                record.generation == self.privacy.generation().get()
                    && record.enabled == self.privacy.is_enabled()
            })
        {
            return Err(WorkerError::JournalUnavailable {
                detail: "the journal does not confirm the launch privacy state".to_owned(),
            });
        }
        Ok(())
    }

    /// Starts the root shell and moves the session to `live`.
    ///
    /// # Errors
    ///
    /// Returns an error when the shell cannot be started. The session is closed with
    /// `root_launch_failed` so a failed creation leaves a record rather than a stuck `creating`.
    pub fn launch(&mut self) -> Result<()> {
        self.check_output(0)?;
        if self.state() != SessionState::Creating {
            return Err(WorkerError::InvalidArgument(
                "a root shell starts once, during creation".to_owned(),
            ));
        }
        if self.history.next_cursor() != 0 {
            return Err(WorkerError::PreconditionFailed {
                detail: "a root shell needs an unused terminal stream".to_owned(),
            });
        }
        self.check_launch_journal()?;
        self.prepared_service = Some(crate::service::PreparedService::open(self)?);
        self.check_launch_journal()?;
        let command = self.config.shell.clone();
        // Before the shell exists, so that whatever it leaves behind stays this worker's.
        crate::ownership::adopt_orphans();
        // A session a workflow started is held to what the daemon accepted it for at the last
        // moment before its process exists. The terminal reads the directory first and asks the
        // terms after, and on Unix reads nothing once they have admitted the start, so a delay in
        // any of that cannot carry the session past its moment and a directory that goes after the
        // terms have looked is not looked for again. On Windows the system reads the directory as
        // it creates the process, so the terms are asked again once the process exists and before
        // it runs, and a start whose moment passed in that read is ended unstarted.
        let terms = std::mem::take(&mut self.start_terms);
        if let Some(chain) = &terms.expected_start {
            self.pty.hold_the_start_to(chain.clone());
        }
        let admit = |directory_is_there: bool| {
            terms.admits(
                &command,
                |_| directory_is_there,
                kr_ipc::clock::boot_elapsed_ms,
            )
        };
        // Where the worker runs in a service of its own and may make a control group below it, the
        // root shell is placed in one before it runs: the boundary a session has is then the group,
        // which holds what the shell leaves behind.
        let (placed, group_refused) =
            match crate::session_group::SessionGroup::prepare(&mut self.pty) {
                Ok(group) => (group, None),
                Err(why) => (None, Some(why)),
            };
        match self.pty.launch(&command, admit) {
            Ok(shell) => {
                // Ownership is established with the shell, not at closure: a process that started
                // and ended while the session ran is still one this session owned, and a boundary
                // created afterwards would never have seen it.
                let had_a_group = placed.is_some();
                let boundary = crate::ownership::boundary_after_placement(
                    shell.foreground_group(),
                    shell.identity(),
                    placed,
                );
                let owned = OwnedProcesses::establish(boundary, shell.identity().clone());
                #[cfg(target_os = "linux")]
                let shell = {
                    let mut shell = shell;
                    shell.leave_held_moments_in(owned.root_held_handle());
                    shell
                };
                if let Some(why) = group_refused {
                    owned.note_unestablished(format!(
                        "the worker runs as a service of its own and could not give the session a \
                         control group, so it rests on its terminal and process group: {why}"
                    ));
                } else if had_a_group
                    && !matches!(
                        owned.boundary(),
                        crate::ownership::OwnershipBoundary::ControlGroup { .. }
                    )
                {
                    owned.note_unestablished(
                        "the root shell was not shown to be in the session's control group, so the \
                         session rests on its terminal and process group",
                    );
                }
                self.owned = Some(owned);
                self.shell = Some(shell);
                self.input.lock().set_state(SessionState::Live);
                self.input
                    .lock()
                    .put_application_state(Some(ApplicationState::ShellReady));
                // What the session is, written where a reader can find it after this worker is
                // gone. Without it a closed session is only a closure record, and the shell it ran,
                // the directory it ran in and when it started are lost with the process.
                let summary = self.publish_summary();
                if let Some(journal) = self.journal.as_mut()
                    && let Err(error) = journal.record_session(&summary)
                {
                    self.note_journal_failure(error);
                }
                self.start_recording_owned();
                Ok(())
            }
            Err(error) => {
                // A shell that started and could not be recorded was ended with its process
                // group; the session's control group, if it has one, is ended too.
                if let Some(placed) = placed {
                    placed.end();
                }
                self.record_closure(ClosureReason::RootLaunchFailed, None);
                Err(error)
            }
        }
    }

    /// Installs the root-editor driver this session was created with.
    ///
    /// It goes in before the reader can report anything, so the first boundary the shell reaches
    /// has somewhere to go. A `native_compat` session installs none, which is what makes its input
    /// forward like any application's.
    pub fn install_fence(&mut self, driver: crate::fence::FenceDriver) {
        self.input.lock().install_fence(driver);
    }

    /// Returns the root-editor driver, for a managed session.
    #[must_use]
    pub fn fence(&self) -> Option<FenceView<'_>> {
        FenceView::of(self.input.lock())
    }

    /// Returns the root-editor driver for a stimulus.
    pub fn fence_mut(&mut self) -> Option<FenceGuard<'_>> {
        FenceGuard::of(self.input.lock())
    }

    /// Records what registered as this session's root integration.
    pub fn record_root_integration(
        &mut self,
        registration: kr_shell_integration::host::handshake::Registration,
    ) {
        self.root_integration = Some(registration);
    }

    /// Returns the last completed takeover receipt.
    ///
    /// A receipt is completed when the reader reports what its cancellation discarded, or when the
    /// hold ends without one. It says `unknown` in the second case rather than a zero nobody
    /// measured.
    #[must_use]
    pub fn last_takeover_receipt(&self) -> Option<crate::fence::TakeoverReceipt> {
        self.input.lock().last_takeover_receipt()
    }

    /// Returns the registered root integration, for diagnostics and session status.
    #[must_use]
    pub const fn root_integration(
        &self,
    ) -> Option<&kr_shell_integration::host::handshake::Registration> {
        self.root_integration.as_ref()
    }

    /// Registers a caller waiting for a launch the reader is deciding.
    pub fn register_launch(
        &mut self,
        transaction: kr_shell_integration::contract::requests::LaunchTransactionId,
    ) -> tokio::sync::oneshot::Receiver<crate::fence::driver::LaunchAnswer> {
        self.input.lock().register_launch(transaction)
    }

    /// Forgets a caller that is no longer waiting.
    pub fn forget_launch(
        &mut self,
        transaction: kr_shell_integration::contract::requests::LaunchTransactionId,
    ) {
        self.input.lock().forget_launch(transaction);
    }

    /// Returns the commands a reader installed after their transaction had been revoked.
    ///
    /// The transaction was over, so no caller is told they were installed; what it means is that the
    /// editor holds a command this session had given up on, and the session records it.
    #[must_use]
    pub fn late_installations(&self) -> Vec<kr_protocol::root::ShellLaunchResult> {
        self.input.lock().late_installations().to_vec()
    }

    /// Carries out what one fence stimulus left for the session to do.
    ///
    /// One pass over the machine's own action list, front to back, carrying out each step where the
    /// machine put it. Nothing is grouped and nothing is reordered: a fence goes to the bridge
    /// before the input it lets go of is queued, a launch is revoked before the interrupt that
    /// revoked it, and a detach is acknowledged only after its attachment is gone. The fence and
    /// the input travel on two writers, so the queue also records where the fence was published,
    /// and nothing behind that point leaves it until the bridge's writer has written the fence.
    pub fn apply_fence_effects(&mut self, effects: crate::fence::Effects) -> FenceOutcome {
        let Applied { mut outcome, owed } = self.input.lock().apply_effects(effects);
        self.finish_fence(owed, &mut outcome);
        outcome
    }

    /// Carries out what a stimulus to the root editor's machine left that needs this session, with
    /// the input domain let go, and then lets out what the response lane owes.
    pub(crate) fn finish_fence(
        &mut self,
        owed: Vec<crate::fence::Step>,
        outcome: &mut FenceOutcome,
    ) {
        self.carry_out(owed, outcome);
        self.pump_replies();
    }

    /// Puts one stimulus to the root editor's machine and carries out what came of it, as one
    /// step of the input domain: nothing is accepted between the stimulus and its effects.
    ///
    /// Returns `None` for a session with no managed root editor.
    pub fn stimulate_fence<F>(&mut self, stimulate: F) -> Option<FenceOutcome>
    where
        F: FnOnce(&mut crate::fence::FenceDriver) -> crate::fence::Effects,
    {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        let effects = stimulate(input.fence_mut()?);
        let Applied { mut outcome, owed } = input.apply_effects(effects);
        drop(input);
        self.finish_fence(owed, &mut outcome);
        Some(outcome)
    }

    /// Runs a stimulus that starts a launch for the typing a barrier names, in one hold of the
    /// input domain, and tells the launch's lane that the worker has dealt with it.
    ///
    /// In that hold and before the machine sees the launch, the barrier's attachment and epoch
    /// are compared with the lease's holder and epoch, and then its position is checked. A
    /// launch that marked one epoch and arrives under another, or from an attachment that does
    /// not hold the keys, is refused as a lost lease with nothing reserved, and a position the
    /// live epoch has not reached is a definite refusal with nothing applied. Once the machine
    /// has reserved the launch or refused it by itself, and in the same hold, the lane of the
    /// requester is given the marker for the barrier's launch number.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::LeaseLost`] and [`WorkerError::PreconditionFailed`] as above.
    pub fn stimulate_fence_after<F>(
        &mut self,
        barrier: &InputBarrier,
        stimulate: F,
    ) -> Result<Option<FenceOutcome>>
    where
        F: FnOnce(&mut crate::fence::FenceDriver) -> crate::fence::Effects,
    {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        input.check_launch_barrier(barrier)?;
        let Some(driver) = input.fence_mut() else {
            return Ok(None);
        };
        let effects = stimulate(driver);
        let Applied { mut outcome, owed } = input.apply_effects(effects);
        if let Some(launch) = barrier.launch.0 {
            input.launch_handled(barrier.attachment_id, launch);
        }
        drop(input);
        self.finish_fence(owed, &mut outcome);
        Ok(Some(outcome))
    }

    /// Refuses a release or a detach of `attachment_id` whose barrier names another attachment, or
    /// typing of the live epoch that has not all arrived. It changes nothing, so a caller that makes
    /// it before the request's dispatch marker refuses the request with no effect and no uncertain
    /// outcome; the action checks again in its own hold.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InvalidArgument`] when the barrier names another attachment, and
    /// [`WorkerError::PreconditionFailed`] when the position has not been reached.
    pub fn check_position(
        &self,
        attachment_id: AttachmentId,
        barrier: &InputBarrier,
    ) -> Result<()> {
        self.input.lock().check_position(attachment_id, barrier)
    }

    /// The same for the barrier of a launch, which also has to name the holder at the current
    /// epoch.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::LeaseLost`] and [`WorkerError::PreconditionFailed`] as
    /// [`Self::stimulate_fence_after`] does.
    pub fn check_launch_barrier(&self, barrier: &InputBarrier) -> Result<()> {
        self.input.lock().check_launch_barrier(barrier)
    }

    /// Returns the input domain this session shares with its keystroke path.
    #[must_use]
    pub fn input(&self) -> Arc<InputShared> {
        Arc::clone(&self.input)
    }

    /// Returns the deadline that the last pass over the lane left for the pump to wake at, read
    /// from the field the pump reads, for this host's own tests.
    ///
    /// Read under the session's hold, it is the value of the pass that was made under the same
    /// hold: no pump pass can come between.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn published_reply_expiry(&self) -> Option<u64> {
        self.input.lock().writer().room.reply_expiry()
    }

    /// Carries out the steps the root editor's machine asked for that need this session, with the
    /// input domain let go.
    ///
    /// They are in the machine's order, and so is whatever the machine ordered after one of them:
    /// a detach is acknowledged only once its attachment is gone.
    fn carry_out(&mut self, owed: Vec<crate::fence::Step>, outcome: &mut FenceOutcome) {
        use crate::fence::Step;

        for step in owed {
            match step {
                Step::EditorBusy(event) => self.hub.publish_event(
                    event.attachment_id,
                    crate::output::OutputDelivery::EditorBusy(event),
                ),
                Step::RemoveAttachment {
                    attachment,
                    discarded,
                } => {
                    #[cfg(feature = "testing")]
                    if let Some((arrived, go)) = self.before_a_removal.take() {
                        let _ = arrived.send(());
                        let _ = go.recv();
                    }
                    // A detach the reader asked for removes exactly the attachment the fence named,
                    // and the keys the machine dropped with it are part of what its lease's end
                    // discarded.
                    let _ = self.detach_counting(attachment, None, discarded);
                }
                Step::Interrupt(_) => {
                    self.interrupt_failed = self
                        .interrupt_foreground()
                        .err()
                        .map(|error| error.to_string());
                }
                Step::CommandHook(id, hook) => {
                    let answer = self.answer_command_hook(*hook);
                    self.input.lock().send(crate::fence::Outbound::EventResult {
                        id,
                        result: Box::new(answer),
                    });
                }
                // What the machine ordered after a step that needed this session is the input
                // domain's again, taken for the one step, and carried out in the machine's order.
                step => {
                    if let Err(step) = self.input.lock().carry_out_step(step, outcome) {
                        unreachable!(
                            "a step that needs the session is carried out above: {step:?}"
                        );
                    }
                }
            }
        }
    }

    /// Answers one command hook out of the session's own configuration and history.
    fn answer_command_hook(
        &mut self,
        hook: crate::fence::CommandHook,
    ) -> kr_shell_integration::contract::transport::EventOutcome {
        use kr_shell_integration::contract::transport::EventOutcome;

        match hook {
            crate::fence::CommandHook::Resolve(params) => {
                // The line is about to run what it names, which can take the terminal from the
                // root shell.
                self.activity.note();
                // The file the shell's own search found is what names the program a description
                // shows, whatever answer the command is given. A command that the records leave
                // out gives the facts nothing.
                if !self
                    .command_records
                    .leaves_out_resolve(params.prompt_generation, self.retains_content())
                {
                    self.description_facts.note_resolved(&params);
                }
                let answer = self.resolve_invocation(&params);
                self.answered.record(
                    params.prompt_generation,
                    &params.executable,
                    answer.bypass.as_ref().copied(),
                );
                EventOutcome::CommandResolved(Box::new(answer))
            }
            crate::fence::CommandHook::Block(block) => {
                let prompt_generation = block.prompt_generation;
                // A block that reports its status is its line's own ending, so a backend no launch
                // took for that line is not waited for any longer.
                if block.finished()
                    && let Some(backends) = self.command_backends.as_ref()
                {
                    backends.line_ended(prompt_generation);
                }
                // One that does not is a command starting, which can take the terminal.
                if !block.finished() {
                    self.activity.note();
                }
                self.record_command_block(*block);
                EventOutcome::CommandBlockRecorded(kr_protocol::root::RootCommandBlockResult {
                    prompt_generation,
                    retained: U64::new(self.command_records.retained()),
                })
            }
        }
    }

    /// Decides what one interactive invocation resolves to.
    ///
    /// Section 12's order is the point: the worker-owned backend has to exist before the native
    /// program does. An invocation that takes the integration is given its backend here, before
    /// the answer the shell runs the program from. Where none can be established, the invocation
    /// runs exactly as it was typed, with no flags added, and is told why. An agent started with
    /// the integration's flags and nothing behind them is worse off than one started without.
    fn resolve_invocation(
        &mut self,
        params: &kr_protocol::root::RootCommandResolveParams,
    ) -> kr_protocol::root::RootCommandResolveResult {
        use kr_protocol::root::CommandBypassReason;
        use kr_shell_integration::host::command::{InvocationContext, Resolution, resolve};

        if !self.state().accepts_input() {
            // Nothing new is started inside a session that is closing or closed. The machine's own
            // fence is gone by then and the phase it left behind says nothing about that, and a
            // session that is still being created has no accepted line to run a command from.
            return Resolution::Bypassed {
                command: params.argv.first().cloned().unwrap_or_default(),
                arguments: params.argv.clone(),
                reason: CommandBypassReason::SessionClosing,
            }
            .to_answer(None);
        }
        let context = InvocationContext {
            // The shell asking is this session's own registered root integration, and a session
            // that never claimed a managed editor never had one to ask through.
            managed_root_shell: self.config.shell_mode.claims_managed_editor()
                && self
                    .input
                    .lock()
                    .fence()
                    .is_some_and(|driver| driver.phase().reports_ready()),
            interactive: params.interactive,
        };
        let resolution = resolve(
            &self.config.launch_profile.command_integrations,
            context,
            &params.argv,
        );
        if !resolution.establishes_backend() {
            return resolution.to_answer(None);
        }
        match self.establish_command_backend(params, &resolution) {
            Some(backend) => resolution.to_answer(Some(backend)),
            None => Resolution::Bypassed {
                command: params.argv.first().cloned().unwrap_or_default(),
                arguments: params.argv.clone(),
                reason: CommandBypassReason::BackendUnavailable,
            }
            .to_answer(None),
        }
    }

    /// Returns the worker-owned backend an integrated invocation runs behind, established now.
    ///
    /// Section 12 requires the backend to exist before the native program does, so it is
    /// established here, before the answer the shell runs the program from. Where none can be (no
    /// backends were set up, no installed connector integrates the command, the platform cannot
    /// publish a credential file), the invocation is answered as a bypass and runs exactly as it
    /// was typed, which is better for the person than an agent started with integration flags and
    /// nothing behind them.
    fn establish_command_backend(
        &self,
        params: &kr_protocol::root::RootCommandResolveParams,
        resolution: &kr_shell_integration::host::command::Resolution,
    ) -> Option<kr_protocol::root::CommandBackend> {
        let backends = self.command_backends.as_ref()?;
        let kr_shell_integration::host::command::Resolution::Integrated {
            command,
            arguments,
            added,
        } = resolution
        else {
            return None;
        };
        let integration = self
            .config
            .launch_profile
            .command_integrations
            .iter()
            .find(|integration| &integration.command == command)?;
        let root_shell = self.root_identity()?;
        match backends.establish(&crate::broker::commands::EstablishRequest {
            prompt_generation: params.prompt_generation,
            typed: &params.argv,
            arguments,
            added,
            integration,
            executable: &params.executable,
            cwd: &params.cwd,
            cwd_revision: params.cwd_revision,
            root_shell,
        }) {
            Ok(backend) => Some(backend),
            Err(why) => {
                // The shell is told only that no launch could be integrated, and the invocation
                // runs as typed. Why goes to this worker's own diagnostics, where a person looking
                // into a command that ran without its integration finds it. The session is held
                // while this is called, which hands the line on and waits for nothing: the volume
                // that made the launch fail may refuse the write, and a standard error that has
                // stopped draining holds only the thread that writes it.
                crate::diagnostics::tell(format_args!(
                    "{command} is not integrated for this launch: {why}"
                ));
                None
            }
        }
    }

    /// The backends an integrated invocation is given, where this session has any.
    #[must_use]
    pub fn command_backends(&self) -> Option<Arc<crate::broker::commands::CommandBackends>> {
        self.command_backends.clone()
    }

    /// Sets up the backends an integrated invocation is given before it runs.
    pub fn set_command_backends(
        &mut self,
        backends: Arc<crate::broker::commands::CommandBackends>,
    ) {
        self.command_backends = Some(backends);
    }

    /// Whether this session keeps content: privacy mode is off, and this session can say so.
    ///
    /// A session that cannot read whether privacy mode is on is taken to be in it, as history and
    /// description facts take it.
    fn retains_content(&self) -> bool {
        !self.privacy.is_enabled() && self.privacy_cleanup.unresolved.is_none()
    }

    /// Takes one command block, and keeps it while this session keeps content.
    ///
    /// A block arrives twice for one command: once when it starts, with no status, and once when
    /// it ends. The second replaces the first rather than joining it, so a reader sees one entry
    /// per command. While privacy mode is on no block is kept, and neither is the ending of a
    /// command that began before or during it, nor a block whose start the shell stamped before
    /// this session resumed keeping records, whenever it arrives.
    ///
    /// A command that ends with a status other than nought is the attention store's to read, once,
    /// whether or not its block is kept: it is queued and written to the journal as the block that
    /// ends it is taken, and a block that ends a command already taken as ended is a repeat. What
    /// is queued is the status and nothing of the line.
    fn record_command_block(&mut self, block: kr_protocol::root::RootCommandBlockParams) {
        // The one place the block's fate is decided, before any store reads it: the description
        // facts take the directory and the ending of a command that is kept, never the command
        // line, and nothing of a command the records leave out.
        let admission =
            self.command_records
                .admit(&block, self.retains_content(), kr_ipc::now_ms());
        if admission == crate::command_records::Admission::Keep {
            let shell = self.root_identity().map(|identity| identity.pid.get());
            self.description_facts.note_command(&block, shell);
        }
        if let Some(exit_status) = self.command_records.take(block, admission) {
            self.command_failed(exit_status);
        }
    }

    /// Queues a command that failed and has the journal take what is queued.
    fn command_failed(&mut self, exit_status: U64) {
        // Read first, before the notice is made or queued.
        let stamp = self
            .order_clock
            .as_ref()
            .map(crate::production::OrderClock::stamp);
        self.notices.push(
            kr_protocol::attention::SessionEventNotice::CommandCompleted { exit_status },
            stamp,
        );
        self.write_session_notices();
    }

    /// Hands the session the order clock a command that failed is stamped from, once: a second
    /// call changes nothing.
    pub fn set_order_clock(&mut self, clock: crate::production::OrderClock) {
        self.order_clock.get_or_insert(clock);
    }

    /// Hands the session the agents whose records end with it, once: a second call changes
    /// nothing.
    pub fn set_agents(&mut self, agents: Arc<crate::signals::Agents>) {
        self.agents.get_or_insert(agents);
    }

    /// Takes a command block as the shell's hook reports it, for this host's own tests. Compiled
    /// away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn feed_command_block(&mut self, block: kr_protocol::root::RootCommandBlockParams) {
        self.record_command_block(block);
    }

    /// Returns the moment this session last resumed keeping command records, for this host's own
    /// tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn command_records_resumed_at(&self) -> Option<kr_protocol::scalars::TimestampMs> {
        self.command_records.resumed_at()
    }

    /// Takes the shell's question in front of a command, as its hook asks it, for this host's own
    /// tests. Compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn feed_command_resolve(&mut self, params: kr_protocol::root::RootCommandResolveParams) {
        let _answer = self.answer_command_hook(crate::fence::CommandHook::Resolve(params));
    }

    /// Returns the queue of this session's own work that its journal is to take.
    #[must_use]
    pub fn notices(&self) -> Arc<crate::notices::SessionNotices> {
        Arc::clone(&self.notices)
    }

    /// Writes the queued agent turns and failed commands to the journal, oldest first, and leaves
    /// queued the first one the journal refuses and every one after it, which a recovery of the
    /// journal writes. Returns whether none is left queued. A session with no journal has nowhere
    /// to write them, and keeps none.
    pub fn write_session_notices(&mut self) -> bool {
        let cursor = self.history.next_cursor();
        let now = kr_ipc::now_ms();
        let Some(journal) = self.journal.as_mut() else {
            self.notices.clear();
            return true;
        };
        while let Some((notice, stamp)) = self.notices.front() {
            if journal
                .record_session_event(&notice, cursor, now, stamp)
                .is_err()
            {
                return false;
            }
            self.notices.taken();
        }
        true
    }

    /// Returns what this session was doing, as the control daemon's descriptions read it.
    #[must_use]
    pub fn description_facts(&self) -> crate::description_facts::DescriptionFacts {
        self.description_facts.clone()
    }

    /// Gives this session the lane its terminal output is offered to the observing components
    /// through, and tells the lane whether privacy mode is on. A session that cannot read whether
    /// it is on is taken to be, as history and description facts take it.
    pub fn observe_with(&mut self, lane: Arc<crate::broker::observation::ObservationLane>) {
        if self.privacy_unresolved() {
            lane.suspend_retention();
        } else {
            lane.set_private(self.privacy.is_enabled());
        }
        self.observation = Some(lane);
    }

    /// Returns the most recent command block the private hooks reported, and none of a period in
    /// which privacy mode was on.
    #[must_use]
    pub fn last_command_block(&self) -> Option<kr_protocol::root::RootCommandBlockParams> {
        if self.retains_content() {
            self.command_records.newest().cloned()
        } else {
            None
        }
    }

    /// Answers one question of a wait for the end of a command of this session: `asked` is the
    /// serial the wait is bound to, and none on the question that binds it.
    ///
    /// Privacy mode, and a session that cannot say whether it is in it, answer `gone` and bind the
    /// wait to nothing; a session that is closing says `closed`; a session whose shell has no
    /// integration, or whose integration was refused, says `no_integration`. A managed session whose
    /// shell has not registered yet has no command to report, which is `none_yet` like any session
    /// at rest.
    pub fn command_result(
        &mut self,
        wait: kr_protocol::ids::CommandWaitId,
        asked: Option<u64>,
    ) -> kr_protocol::session_command_result::SessionCommandResultResult {
        use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
        let keeping = self.retains_content();
        if keeping {
            if !self.state().is_running() {
                return SessionCommandResultResult::only(CommandResultState::Closed);
            }
            let refused = self
                .fence()
                .is_some_and(|driver| driver.qualification_refusal().is_some());
            if self.config().shell_mode == ShellMode::NativeCompat || refused {
                return SessionCommandResultResult::only(CommandResultState::NoIntegration);
            }
        }
        self.command_records.answer(wait, asked, keeping)
    }

    /// Returns how many launch confirmations this session is still waiting on its reader for.
    ///
    /// `None` for a session that cannot have one, which is one with no managed root editor. Every
    /// other session answers with a count, and a count of zero is an answer: section 9's sleep
    /// demand reads this, and "none outstanding" and "this host cannot say" are different facts.
    ///
    /// An entry lives from the moment the request is registered until the reader's decision is
    /// delivered. The revocation A-17 sends at 250 ms does not end it: the launch is still with
    /// the reader and the caller is still waiting. What ends it is the reader's answer, the bridge
    /// going, or the session closing, each of which delivers an answer to whoever was waiting.
    #[must_use]
    pub fn outstanding_launches(&self) -> Option<u64> {
        self.input.lock().outstanding_launches()
    }

    /// Says what stands between a caller and a launch at the root editor.
    ///
    /// `None` for a session that has no managed root editor.
    #[must_use]
    pub fn launch_standing(&self) -> Option<kr_shell_integration::contract::fence::LaunchStanding> {
        self.input.lock().launch_standing()
    }

    /// Sends the terminal's configured interrupt to the foreground process group.
    fn interrupt_foreground(&mut self) -> Result<()> {
        if self.pty.interrupt_foreground().is_ok() {
            return Ok(());
        }
        let shell = self.shell.as_mut().ok_or(WorkerError::SessionClosed)?;
        shell.interrupt()
    }

    /// Returns the session's identity.
    #[must_use]
    pub const fn id(&self) -> SessionId {
        self.config.session_id
    }

    /// Returns the program the session started as its root shell.
    #[must_use]
    pub fn shell_program(&self) -> &str {
        &self.config.shell.program
    }

    /// Returns what this session was created as.
    #[must_use]
    pub const fn config(&self) -> &SessionConfig {
        &self.config
    }

    /// Returns the lifecycle state.
    #[must_use]
    pub fn state(&self) -> SessionState {
        self.input.lock().state()
    }

    /// Returns the session epoch.
    #[must_use]
    pub const fn epoch(&self) -> SessionEpoch {
        self.config.session_epoch
    }

    pub(crate) fn read_privacy(&self) -> &crate::history::ReadPrivacy {
        self.history.read_privacy()
    }

    /// Sample before reading any output that can wait for ingestion.
    #[must_use]
    pub fn output_read_mark(&self) -> crate::history::ReadMark {
        self.read_privacy().mark()
    }

    /// Returns the cursor after the last output byte.
    #[must_use]
    pub const fn output_cursor(&self) -> u64 {
        self.history.next_cursor()
    }

    /// Records every process the session's ownership boundary currently holds.
    ///
    /// The set is built up while the session runs. A process that appears once and is gone by the
    /// next look was still this session's, and is accounted for in its closure record.
    pub fn observe_owned(&mut self) {
        if let Some(owned) = self.owned.as_mut() {
            owned.observe();
        }
        self.submit_owned();
    }

    /// Copies out what an observation of the session's processes works on, so that the processes
    /// can be read without holding the session.
    ///
    /// Reading them asks the kernel about every process the session might own. Nothing else that
    /// happens to the session waits for that when it is made on the copy: [`Self::finish_observation`]
    /// puts the result back, and does what [`Self::observe_owned`] does after its own reading.
    #[must_use]
    pub fn begin_observation(&self) -> Option<crate::ownership::Observation> {
        // A closed session has written its record, and a reading made for it now would be thrown
        // away.
        if self.state() == SessionState::Closed {
            return None;
        }
        self.owned.as_ref().map(OwnedProcesses::begin_observation)
    }

    /// Puts back what an observation made on a copy found, and writes the record of what the
    /// session owns.
    pub fn finish_observation(&mut self, observation: crate::ownership::Observation) {
        if let Some(owned) = self.owned.as_mut() {
            owned.finish_observation(observation);
        }
        self.submit_owned();
    }

    /// Writes the record of what the session owns, once, and starts the thread that keeps it up to
    /// date.
    ///
    /// The thread is started first, so that a thread that cannot be started is in the first record
    /// as something this host could not establish. The first record is written here and waited
    /// for, beside the session's summary, so a worker that dies a moment later leaves the root
    /// shell named. It holds only the root: the shell has already started, and what it starts is
    /// recorded by the observations that follow. Every later record goes through the thread, so
    /// nothing waits for the disk while the session is locked, except the request that makes room
    /// for a program, which waits for its record for a bound ([`Self::begin_external`]).
    ///
    /// A first write that fails is reported like any other journal failure and does not stop the
    /// thread from being used: it sends the record again at every observation, so the record is
    /// there as soon as the journal answers.
    fn start_recording_owned(&mut self) {
        self.start_owned_writer();
        let (Some(owned), Some(journal)) = (self.owned.as_ref(), self.journal.as_mut()) else {
            return;
        };
        let record = owned.record();
        if let Err(error) = journal.record_owned(self.config.session_id, &record) {
            self.note_journal_failure(error);
        }
        if let Some(writer) = self.owned_writer.as_ref() {
            writer.submit(record);
        }
    }

    /// Adds a server the worker started for the session as a root of the record, and hands the
    /// writer the record with it in.
    ///
    /// Returns what says whether the record was written, for the caller to wait for outside the
    /// session's lock. A server whose record is not on disk is one a daemon cannot stop after this
    /// worker dies, so a caller that starts a server waits for the answer, and takes anything but
    /// `true` before its deadline (a failed write, a writer that has gone, no answer in time) as a
    /// record that was not written.
    ///
    /// # Errors
    ///
    /// Returns why no record can be written. A session that is closing or closed refuses a new
    /// server: nothing the closure has begun to stop would find it. A session that keeps no record
    /// of its processes refuses it too. In the third case, a session with no journal file or a
    /// thread that could not be started, the server is already a root of the in-memory record, so
    /// the session's own closure stops it, and the caller treats the launch as one whose record
    /// was not written.
    pub fn record_backend(
        &mut self,
        identity: kr_protocol::identity::ProcessStartIdentity,
        within_boundary: bool,
        job: Option<std::sync::Arc<crate::ownership::BackendJob>>,
    ) -> std::result::Result<tokio::sync::oneshot::Receiver<bool>, String> {
        // The state is the input domain's, read while this session is held: the lifecycle only
        // changes under the session, so it cannot change between this and the record below.
        if !self.state().accepts_input() {
            return Err("this session is closing, so no server is started for it".to_owned());
        }
        let owned = self
            .owned
            .as_mut()
            .ok_or_else(|| "this session records no processes".to_owned())?;
        owned.add_backend(identity, within_boundary, job);
        let record = owned.record();
        self.start_owned_writer();
        self.owned_writer
            .as_ref()
            .map(|writer| writer.submit_acknowledged(record))
            .ok_or_else(|| {
                "this session keeps no record of its processes on disk, or the thread that \
                 writes it could not be started"
                    .to_owned()
            })
    }

    /// Makes room for a program to be started outside the session's job, and writes the record that
    /// says one was, before the program exists.
    ///
    /// The record goes through the thread that keeps the record of what the session owns, as every
    /// other write of it does, and is waited for under the session's lock: the thread writes in the
    /// order the records reach it, so an older record that it holds cannot be written after this
    /// one and take the line away, and the program is not created until the line is on disk. A
    /// write made on the session's own connection beside the thread would have no such order.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::SessionClosed`] for a session that is closing, and why no record can
    /// be written or no room is left.
    pub fn begin_external(&mut self) -> Result<()> {
        if !self.state().accepts_input() {
            return Err(WorkerError::SessionClosed);
        }
        let owned = self
            .owned
            .as_mut()
            .ok_or_else(|| WorkerError::ResourceUnavailable {
                detail: "this session records no processes".to_owned(),
            })?;
        owned
            .begin_external()
            .map_err(|detail| WorkerError::QuotaExceeded { detail })?;
        let record = owned.record();
        self.start_owned_writer();
        let unwritten = || WorkerError::JournalUnavailable {
            detail: "the record that says a program was started could not be written, so none is \
                     started"
                .to_owned(),
        };
        let written = self
            .owned_writer
            .as_ref()
            .ok_or_else(|| WorkerError::JournalUnavailable {
                detail: "this session keeps no record of its processes on disk".to_owned(),
            })?
            .submit_acknowledged(record);
        // The answer is polled, not awaited: the wait blocks, and this call can be made where the
        // executor does not allow a blocking receive. The write waits at most as long as the
        // writer's own wait for the journal, and a write that comes after the bound is a line that
        // no program followed.
        let waited_until = std::time::Instant::now() + EXTERNAL_RECORD_WAIT;
        if crate::runtime::off_the_executor(|| record_is_on_disk(written, waited_until)) {
            Ok(())
        } else {
            Err(unwritten())
        }
    }

    /// Records a program the worker started outside the session's job. The closure lists it while
    /// it runs; nothing stops it.
    pub fn add_external(
        &mut self,
        identity: kr_protocol::identity::ProcessStartIdentity,
        name: &str,
    ) {
        if let Some(owned) = self.owned.as_mut() {
            owned.add_external(identity, name);
        }
    }

    /// Holds the next write of the record of what the session owns, for this host's own tests. See
    /// [`crate::owned_writer::OwnedWriter::hold_next_write`]. It is compiled away in every shipped
    /// build.
    ///
    /// Returns `None` for a session that has no thread writing the record.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn hold_next_owned_write(
        &self,
    ) -> Option<(
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    )> {
        self.owned_writer
            .as_ref()
            .map(crate::owned_writer::OwnedWriter::hold_next_write)
    }

    /// Returns the profile this session's worker runs under.
    #[must_use]
    pub const fn worker_profile(&self) -> kr_protocol::identity::WorkerProfile {
        self.config.worker_profile
    }

    /// Reads what runs below a server the worker started for the session, and returns the
    /// processes recorded below it that have not been read as ended, the ones read earlier
    /// included. The record is handed to the thread that keeps it up to date.
    pub fn read_below_server(
        &mut self,
        server: &kr_protocol::identity::ProcessStartIdentity,
    ) -> Vec<kr_protocol::identity::ProcessStartIdentity> {
        let Some(owned) = self.owned.as_mut() else {
            return Vec::new();
        };
        owned.observe();
        let below = owned.below_backend(server);
        self.submit_owned();
        below
    }

    /// Notes that the retirement of a server the worker started for the session is over, and what
    /// it found, and hands the writer the record without the server as a root.
    pub fn retire_backend(
        &mut self,
        root: &kr_protocol::identity::ProcessStartIdentity,
        emptiness: crate::broker::server::Emptiness,
    ) {
        if let Some(owned) = self.owned.as_mut() {
            owned.retire_backend(root, emptiness);
            self.submit_owned();
        }
    }

    /// Reads whether a process recorded below a server has left the session for a control daemon's
    /// own scope, which is noted when it has: the ending of the server asks and forces only what
    /// is the session's.
    pub fn process_has_left(
        &mut self,
        process: &kr_protocol::identity::ProcessStartIdentity,
    ) -> bool {
        self.owned
            .as_mut()
            .is_some_and(|owned| owned.read_left(process))
    }

    /// Notes that a process the session owns was ended by force.
    pub fn note_process_forced(&mut self, process: &kr_protocol::identity::ProcessStartIdentity) {
        if let Some(owned) = self.owned.as_mut() {
            owned.note_forced(process);
        }
    }

    /// Notes that a process the session owns could not be signalled, and why: something this host
    /// could not do, which the closure carries into its receipt.
    pub fn note_process_unsignalled(
        &self,
        process: &kr_protocol::identity::ProcessStartIdentity,
        why: &str,
    ) {
        if let Some(owned) = self.owned.as_ref() {
            owned.note_unestablished(format!(
                "process {} was not signalled: {why}",
                process.pid.get()
            ));
        }
    }

    /// Take the writer after the test executor has stopped. Join it outside the session lock.
    ///
    /// # Panics
    /// Panics if the session has not recorded its closure.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn take_owned_writer_for_tests(&mut self) -> Option<crate::owned_writer::OwnedWriter> {
        assert!(self.closure().is_some(), "the worker session is closed");
        self.owned_writer.take()
    }

    /// Makes every write of the record of the session's processes fail from now on, for this
    /// host's own tests. It is compiled away in every shipped build.
    #[cfg(feature = "testing")]
    pub fn refuse_owned_writes(&mut self) {
        self.start_owned_writer();
        if let Some(writer) = self.owned_writer.as_ref() {
            writer.refuse_writes();
        }
    }

    /// Starts the thread that writes the record, if there is none and the journal is a file. A
    /// thread that cannot be started is noted as something this host could not establish, and
    /// is tried again at the next observation.
    fn start_owned_writer(&mut self) {
        if self.owned_writer.is_some() {
            return;
        }
        let (Some(owned), Some(path)) = (
            self.owned.as_ref(),
            self.journal.as_ref().and_then(Journal::path),
        ) else {
            return;
        };
        let file = self.journal.as_ref().and_then(Journal::launch_file);
        match crate::owned_writer::OwnedWriter::start(
            path,
            self.config.session_id,
            file,
            Arc::clone(&self.health),
        ) {
            Ok(writer) => self.owned_writer = Some(writer),
            Err(error) => owned.note_unestablished(format!(
                "the thread that keeps the record of the session's processes up to date could \
                 not be started: {error}"
            )),
        }
    }

    /// Hands the thread the record of what the session owns as it stands.
    fn submit_owned(&mut self) {
        self.start_owned_writer();
        if let (Some(owned), Some(writer)) = (self.owned.as_ref(), self.owned_writer.as_ref()) {
            writer.submit(owned.record());
        }
    }

    /// Returns the reading this session's desktop watch wants next, when it wants one.
    ///
    /// Asked under the session, answered outside it. Taking a reading talks to the platform and
    /// can run a command, and a session held while that happened would keep the fence timer and
    /// the bridge reader out of it for as long as the platform took to answer.
    #[must_use]
    pub fn desktop_probe(&self, now: std::time::Instant) -> Option<crate::desktop::Probe> {
        // A session that is closing asks nothing more of the platform: what it is bound to stops
        // mattering the moment it begins to stop, and a reading in flight then has nothing left
        // to decide.
        if !self.state().is_running() || self.state() == SessionState::Closing {
            return None;
        }
        self.desktop.due(now)
    }

    /// Returns whether the login session a desktop-bound worker was bound to has ended.
    ///
    /// A headless worker is bound to nothing and answers false: outliving a logout is what that
    /// profile is for. A desktop-bound one is bound to one graphical login, and a login that has
    /// ended means the desktop this session belongs to is gone with it.
    ///
    /// This asks nothing: it reports what the watch is already holding, and a reading reaches it
    /// through [`Self::apply_desktop_reading`]. Once the desktop has gone the answer stays: a new
    /// login is a different desktop and nothing is ever rebound to it.
    #[must_use]
    pub const fn desktop_lost(&self) -> bool {
        self.desktop.lost()
    }

    /// Folds one desktop reading in, and says whether the desktop has gone.
    ///
    /// A reading taken for a question the watch has since stopped asking is discarded by the watch
    /// itself, so a sample that was in flight while the binding moved decides nothing.
    pub fn apply_desktop_reading(
        &mut self,
        now: std::time::Instant,
        probe: &crate::desktop::Probe,
        sample: &crate::desktop::Sample,
    ) -> bool {
        // A reading that came back after the session began to close decides nothing, and writing
        // the binding it adopted into the journal then would record a desktop for a session that
        // is already stopping.
        if !self.state().is_running() || self.state() == SessionState::Closing {
            return self.desktop.lost();
        }
        let lost = self.desktop.apply(now, probe, sample);
        // A watch that had nothing to bind to when the shell started adopts the desktop as soon as
        // the platform answers. What it adopted is what this session reports from then on, so the
        // record, the closure and a status read never name a different desktop from the one being
        // watched. The journal's copy is written again with it, so that a reader of the journal
        // sees the desktop that was watched and not the one the shell started with. The control
        // daemon's registry takes the desktop when a daemon adopts the worker again.
        if !self.config.desktop.desktop_session_id.is_present()
            && let Some(bound) = self.desktop.bound_binding()
        {
            self.config.desktop = bound;
            let summary = self.publish_summary();
            if let Some(journal) = self.journal.as_mut()
                && let Err(error) = journal.record_session(&summary)
            {
                self.note_journal_failure(error);
            }
        }
        lost
    }

    /// Returns what the session owns, once its shell has started.
    #[must_use]
    pub const fn owned(&self) -> Option<&OwnedProcesses> {
        self.owned.as_ref()
    }

    /// Returns the root shell's process identity while one is running.
    #[must_use]
    pub fn root_identity(&self) -> Option<kr_protocol::identity::ProcessStartIdentity> {
        self.shell.as_ref().map(|shell| shell.identity().clone())
    }

    /// Returns the identities of the directory the root shell started in and of every directory
    /// above it, nearest first, as the worker read them from the directory it opened before the
    /// root shell's process existed, when its start was held to a chain.
    #[must_use]
    pub fn start_chain(&self) -> Option<&[kr_transfer::ObjectIdentity]> {
        self.shell.as_ref().and_then(RootShell::start_chain)
    }

    /// Returns whether this session's terminal has been handed to a start of its root shell, for
    /// this host's own tests: false for a session whose start was refused before it began.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn terminal_was_used(&self) -> bool {
        self.pty.was_used()
    }

    /// Returns a reader for the terminal's output.
    ///
    /// # Errors
    ///
    /// Returns an error when the reader cannot be cloned.
    pub fn output_reader(&self) -> Result<impl crate::pty::OutputReader + use<>> {
        self.pty.reader()
    }

    /// Returns the writer for terminal input.
    ///
    /// # Errors
    ///
    /// Returns an error when the writer has already been taken.
    pub fn input_writer(&self) -> Result<Box<dyn std::io::Write + Send>> {
        self.pty.writer()
    }

    /// Returns the handle the writer waits on before it hands the terminal more input.
    #[must_use]
    pub fn input_waiter(&self) -> Option<crate::pty::InputWaiter> {
        self.pty.input_waiter()
    }

    /// Returns the handle the read loop waits on when the application has written nothing.
    #[must_use]
    pub fn output_waiter(&self) -> Option<crate::pty::OutputWaiter> {
        self.pty.output_waiter()
    }

    /// Ends the lease that was in force and returns what it left the writer holding.
    ///
    /// The fence and the count are one step, taken on the boundary the writer also takes: after
    /// this returns, no write of that lease's bytes can begin, and none was part way through while
    /// the count was taken. That is what makes the number a receipt can quote exact rather than an
    /// estimate of what a writer might still be doing.
    ///
    /// `base` is what the end discards beyond what the writer still held, which the domain adds
    /// to the notice its lane is given.
    fn end_lease(&mut self, input: &mut InputDomain, base: u64) -> LeaseEnded {
        // The engine learns who holds the keys here. The fence itself is published by the domain,
        // inside the writer's boundary and after it has read whether a paste is open, which is what
        // makes the count it takes exact.
        self.engine.set_lease_holder(
            input.holder(),
            kr_protocol::ids::InputLeaseEpoch::new(input.epoch()),
        );
        input.end_lease(base)
    }

    /// Sets the name of the application in the session's foreground, or clears it when the
    /// foreground is no application, and writes the session's record again when it changed.
    ///
    /// The name is the one a person recognises, as the foreground-application producer learns it,
    /// and that producer calls this. A session that has closed names no application, and the
    /// producer does not set one again.
    pub fn set_application(&mut self, application: Option<String>) {
        if self.application == application {
            return;
        }
        self.application = application;
        let summary = self.publish_summary();
        if let Some(journal) = self.journal.as_mut()
            && let Err(error) = journal.record_session(&summary)
        {
            self.note_journal_failure(error);
        }
    }

    // Clear the live name without a store write. Only a committed transition removes the
    // journal row. A retry that reads a repaired record can leave an image name there.
    fn forget_application(&mut self) {
        self.application = None;
        self.publish_summary();
        self.published.forget_names(self.name_generation());
    }

    /// Returns the summary this session last published outside its own lock, which a read that
    /// cannot take the session answers from.
    #[must_use]
    pub fn published(&self) -> Arc<crate::published::PublishedSummary> {
        Arc::clone(&self.published)
    }

    /// Renders the session for the wire and publishes what it rendered, so a read that cannot
    /// take the session has it. Every place that builds the session's record again goes through
    /// here.
    fn publish_summary(&self) -> SessionSummary {
        let summary = self.summary();
        self.published.set(summary.clone());
        summary
    }

    /// Renders the session for the wire.
    #[must_use]
    pub fn summary(&self) -> SessionSummary {
        SessionSummary {
            application: self.application.clone(),
            ..self.summary_without_application()
        }
    }

    /// A snapshot or close result can outlive the privacy generation in which
    /// the worker learnt a script's name. Only a fresh session read needs it.
    pub(crate) fn summary_without_application(&self) -> SessionSummary {
        // The lifecycle state and what the application is doing are the domain's at one moment, and
        // are read in one hold of it before the record is built, so that nothing in the record is
        // built with the domain held.
        let (state, application_state) = {
            let input = self.input.lock();
            (input.state(), input.application_state())
        };
        SessionSummary {
            session_id: self.config.session_id,
            session_epoch: self.config.session_epoch,
            environment_id: self.config.environment_id,
            display_number: self.config.display_number,
            state,
            shell_mode: self.config.shell_mode,
            shell_path: self.config.shell.program.clone(),
            cwd: self.config.shell.cwd.clone(),
            worker_profile: self.config.worker_profile,
            desktop: self.config.desktop.clone(),
            created_at_ms: self.created_at_ms,
            dimensions: self.attachments.dimensions(),
            attachment_count: U64::new(self.attachments.len() as u64),
            application_state: Nullable(application_state),
            root_process: Nullable(self.root_identity()),
            closure: Nullable(self.closure.clone()),
            environment_sources: self.environment_sources,
            root: self.root,
            application: None,
        }
    }

    /// Returns the geometry and its owner.
    #[must_use]
    pub fn geometry(&self) -> GeometryState {
        self.attachments.geometry()
    }

    /// Returns the input lease.
    #[must_use]
    pub fn lease(&self) -> InputLeaseState {
        self.input.lock().lease()
    }

    /// Moves the session's canonical size, in the kernel and in the grid together.
    ///
    /// They are one size. A terminal whose kernel size and canonical grid disagreed would place
    /// its cursor by one and wrap by the other, so neither is moved without the other.
    ///
    /// Telling the subscribers is the caller's, not this function's. A resize advances the
    /// engine's projection, so every client's screen is at the old size and nothing continues from
    /// it - but the screen each one is then given is drawn for the window that attachment has, and
    /// that window is in the attachment table, which the caller commits after this returns.
    /// Installing here would draw the new grid through the old window.
    fn resize_canonical(&mut self, dimensions: Dimensions) -> Result<()> {
        // The kernel moves first, and the reason is which failure can be undone. A grid that
        // resized has reflowed: rows moved between the screen and the history, and putting the
        // size back would not put those rows back, so a kernel refusal after a successful grid
        // resize would leave the two permanently disagreeing about one size. The kernel's own size
        // is two numbers it stores, so a refusal from the grid can be answered by putting them
        // back, and the only cost is that the application is told the window changed twice.
        //
        // The grid still refuses before it allocates: a size whose two screen buffers do not fit
        // this session's budget is refused with the grid unchanged.
        let previous = self.pty.dimensions();
        self.pty.resize(dimensions)?;
        if let Err(error) = self.engine.resize(dimensions) {
            // Back to the size the grid still has. A second window-change notification is visible
            // to the application; a kernel and a grid that disagree for the rest of the session
            // are not, until something draws in the wrong place.
            if let Err(rollback) = self.pty.resize(previous) {
                // Both directions have now failed, which means the terminal is taking nothing at
                // all. Reporting the first refusal alone would say the size did not move when the
                // kernel's did, so this says what actually happened and names both.
                return Err(WorkerError::ResourceUnavailable {
                    detail: format!(
                        "the canonical grid refused {}x{} ({error}) and the terminal would not go \
                         back to {}x{} ({rollback}), so the two no longer agree",
                        dimensions.columns.get(),
                        dimensions.rows.get(),
                        previous.columns.get(),
                        previous.rows.get()
                    ),
                });
            }
            return Err(error);
        }
        Ok(())
    }

    /// Tells every subscriber that its view of this session is no longer continuous.
    fn require_resync_of_every_subscriber(&mut self) {
        let next = self.history.next_cursor();
        let oldest = self.history.oldest_retained_cursor();
        for attachment_id in self.hub.subscribers() {
            self.hub
                .require_resync(attachment_id, ResyncReason::ProjectionReset, next, oldest);
        }
    }

    /// Installs a fresh screen for every subscriber, naming why the last one does not continue.
    ///
    /// A projected subscriber is installed again *in band*, with the reason: the projection
    /// protocol has a reset of its own, and a client that has been sent one followed by a fresh
    /// snapshot needs no round trip to ask for what it has already been given. A direct subscriber
    /// has no such event, so it is told to resynchronise and asks for a screen itself.
    fn reinstall_every_subscriber(&mut self, reason: ProjectionResetReason) {
        let next = self.history.next_cursor();
        let oldest = self.history.oldest_retained_cursor();
        // The screen was reflowed, so a terminal kept off the stream by what the last one could
        // not carry is asked again of this one, before it is installed in the form it is then
        // given. Waiting for output would leave it projected for as long as the application is
        // quiet. One that screen frees is not handed the stream while the parser stands inside a
        // sequence, so the boundary is settled for it as well.
        self.reconsider_incomplete_restorations();
        self.settle_forwarding(None);
        for attachment_id in self.hub.subscribers() {
            if self.presentation_of(attachment_id) == crate::output::Presentation::Projected {
                let Ok(dimensions) = self.attachment_dimensions(attachment_id) else {
                    continue;
                };
                // Forgetting its base is what makes this an install rather than a continuation.
                self.projections.forget(attachment_id);
                // The screen it is installed with is a projection, so it is served one from here:
                // left as the stream, the next delivery would find the two disagreeing and tell it
                // to begin again, throwing away the screen it has just been sent.
                self.hub
                    .set_presentation(attachment_id, crate::output::Presentation::Projected);
                let _ = self.publish_projection(attachment_id, dimensions, Some(reason), oldest);
                continue;
            }
            self.hub
                .require_resync(attachment_id, ResyncReason::ProjectionReset, next, oldest);
        }
    }

    /// Tells the canonical grid where a side effect currently goes.
    ///
    /// A bell, a clipboard write or a notification leaves the terminal, so it goes to exactly one
    /// place: the attachment holding the input lease. Every path that moves the lease passes
    /// through here, so the destination can never be an attachment that stopped holding it.
    fn note_lease_holder(&mut self, input: &mut InputDomain) {
        self.engine.set_lease_holder(
            input.holder(),
            kr_protocol::ids::InputLeaseEpoch::new(input.epoch()),
        );
        input.publish_lease();
    }

    /// Returns the canonical grid this session's screen lives on.
    #[must_use]
    pub const fn engine(&self) -> &crate::projection::TerminalEngine {
        &self.engine
    }

    /// Returns the bytes that put one attachment's terminal into the session's current screen.
    ///
    /// This is what an attachment is given in place of replayed history. It carries no sequence
    /// that can ring, copy, notify, download, launch or ask anything, because the operations it is
    /// built from have no member that can: a terminal that was not there when the history happened
    /// does not have the history happen to it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::UnknownAttachment`] when the identifier names no attachment of this
    /// session.
    pub fn restoration(&mut self, attachment_id: AttachmentId) -> Result<(u64, Vec<u8>)> {
        let scope = self.content_scope(attachment_id);
        let dimensions = self.attachment_dimensions(attachment_id)?;
        let keyboard = self.attachments.keyboard_control(attachment_id);
        let (cursor, restoration, settled) =
            self.engine
                .restoration(dimensions, InputDomain::shut_gate(), keyboard, scope);
        // Taking a snapshot settles the screen, and whatever that released belongs to the
        // attachments that were already watching. Delivering it here is what stops one client's
        // snapshot swallowing a character that was owed to another.
        self.deliver(settled);
        self.note_restoration(attachment_id, &restoration);
        Ok((cursor, restoration.bytes))
    }

    /// Narrows what one attachment may be shown of the session's screen.
    ///
    /// It is recorded with the attachment because every later repaint has to answer the same
    /// question and the caller is not there to be asked again. An attachment nobody narrows is
    /// drawn the whole screen, which is the local case: a caller the operating system
    /// authenticated as this user holds no grant to be narrowed by.
    pub fn narrow_content(&mut self, attachment_id: AttachmentId, scope: crate::render::Scope) {
        self.content_scopes.insert(attachment_id, scope);
        // What a screen drawn for this caller carries depends on how much of the session's screen
        // it is drawn, so the answer the table holds is asked again here. Left to the caller's
        // first subscription, a window report made before it would say the stream is what the
        // caller is given, and the subscription would then say it is not.
        if let Ok(dimensions) = self.attachment_dimensions(attachment_id) {
            self.ask_restoration(attachment_id, dimensions);
        }
    }

    /// Asks the screen the session holds now whether a restoration drawn for one attachment would
    /// carry everything, and records the answer.
    ///
    /// Nothing is drawn for anybody and nothing is counted among what renderings left out. The
    /// screen is read as it stands, so a caller that wants the settled one has settled it.
    fn ask_restoration(&mut self, attachment_id: AttachmentId, dimensions: Dimensions) {
        let keyboard = self.attachments.keyboard_control(attachment_id);
        let scope = self.content_scope(attachment_id);
        let carried = self
            .engine
            .carried_by_restoration(dimensions, keyboard, scope);
        self.attachments
            .note_restoration(attachment_id, carried.continues_the_stream());
    }

    /// Records that an attachment was made under a grant, so an authority revision or the grant's
    /// own expiry fences what it was admitted to do.
    pub fn note_granted_attachment(&mut self, attachment_id: AttachmentId, by: GrantedBy) {
        self.input.lock().note_granted_attachment(attachment_id, by);
    }

    /// Returns true while an attachment made under a grant is still this session's.
    #[must_use]
    pub fn holds_granted_attachment(&self, attachment_id: AttachmentId) -> bool {
        self.input.lock().holds_granted_attachment(attachment_id)
    }

    /// Returns true while an attachment made under a grant is this session's and the reach of an
    /// authority revision names the grant or the device it was made under.
    #[must_use]
    pub fn granted_attachment_within(
        &self,
        attachment_id: AttachmentId,
        reach: &kr_protocol::worker::RevisionReach,
    ) -> bool {
        self.input
            .lock()
            .granted_attachment_within(attachment_id, reach)
    }

    /// Returns how much of the screen one attachment's caller may be shown.
    ///
    /// An attachment with no recorded scope is drawn the whole screen. That is the local case: a
    /// caller the operating system authenticated as this user is not narrowed by a grant, because
    /// it holds none.
    fn content_scope(&self, attachment_id: AttachmentId) -> crate::render::Scope {
        self.content_scopes
            .get(&attachment_id)
            .copied()
            .unwrap_or_default()
    }

    /// Whether the attachment's recorded scope is the previewed screen, which is what a share's
    /// attachment is drawn: a device that holds a share looks at a preview and is not the owner of
    /// a file that a paste could name, whatever else its attachment was granted.
    #[must_use]
    pub fn is_drawn_the_previewed_screen(&self, attachment_id: AttachmentId) -> bool {
        matches!(
            self.content_scope(attachment_id),
            crate::render::Scope::PreviewedScreen
        )
    }

    /// Returns the moment this attachment's first subscription held to a history scope began,
    /// recording `now_ms` as that moment when it has none.
    ///
    /// A live view whose grant keeps no retained history reaches what is recorded from that moment
    /// on, and every later subscription and fresh snapshot of the attachment keeps it.
    pub fn live_view_began(&mut self, attachment_id: AttachmentId, now_ms: u64) -> u64 {
        *self.live_views.entry(attachment_id).or_insert(now_ms)
    }

    /// Returns the attachment whose subscription held to a history scope this connection is
    /// delivering now, and the moment that attachment's live view began.
    ///
    /// A fresh snapshot on the connection is about that subscription, and replaces what its
    /// transitions are decided by. `None` is a connection delivering no such subscription, whose
    /// snapshot keeps nothing.
    #[must_use]
    pub fn scoped_subscription(&self, connection: ConnectionId) -> Option<(AttachmentId, u64)> {
        let (attachment_id, _) = self
            .resource_views
            .iter()
            .find(|(_, view)| view.connection == connection && view.current)?;
        let began = self.live_views.get(attachment_id)?;
        Some((*attachment_id, *began))
    }

    /// Holds one subscription's view to the filter its snapshot was taken through.
    ///
    /// Called under the lock that snapshot was taken under, so no transition is published between
    /// the two, and every transition the view is told about after it is decided against exactly
    /// the position and the resources the snapshot carried: `cursor` is that position and `shown`
    /// every resource of the whole snapshot, not one page, that has not ended. It replaces
    /// whatever the attachment's earlier subscription or snapshot was decided by, all of it
    /// together, and makes this the subscription its connection is delivering now.
    pub fn hold_resources(
        &mut self,
        attachment_id: AttachmentId,
        connection: ConnectionId,
        filter: crate::history_filter::HistoryFilter,
        cursor: crate::broker::ReplayCursor,
        shown: BTreeSet<PendingResourceId>,
    ) {
        self.replace_subscription_of(connection);
        self.resource_views.insert(
            attachment_id,
            ScopedResources {
                connection,
                current: true,
                filter,
                generation: cursor.generation,
                cursor: cursor.sequence,
                shown,
            },
        );
    }

    /// Lets a subscription that came with no history scope be told every transition, as a view
    /// with no scope always was, whatever an earlier subscription of the attachment was held to.
    pub fn release_resources(&mut self, attachment_id: AttachmentId, connection: ConnectionId) {
        self.resource_views.remove(&attachment_id);
        self.replace_subscription_of(connection);
    }

    /// Notes that `connection` is starting a subscription that replaces the one it was delivering.
    ///
    /// The one it replaces keeps its own decisions for what it still has queued, and a fresh
    /// snapshot on the connection is no longer about it. A view whose subscription has already
    /// ended is forgotten here.
    fn replace_subscription_of(&mut self, connection: ConnectionId) {
        let hub = &self.hub;
        self.resource_views
            .retain(|attachment_id, _| hub.presentation_of(*attachment_id).is_some());
        for view in self.resource_views.values_mut() {
            if view.connection == connection {
                view.current = false;
            }
        }
    }

    /// Returns the screen one attachment joins on, in the form that attachment is served in.
    ///
    /// The two forms are not interchangeable. An attachment whose own terminal is the session's
    /// size and can take the stream is handed bytes, because its screen *is* a terminal and the
    /// restoration has to put that terminal into the session's state before live output resumes. A
    /// projected attachment is handed the canonical grid as state and draws it itself, which is
    /// what lets a terminal of another size show the session without being sent bytes that assume
    /// it is the session's size.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::UnknownAttachment`] when the identifier names no attachment of this
    /// session.
    pub fn join(&mut self, attachment_id: AttachmentId) -> Result<Joined> {
        // Whether this attachment may be handed the stream at all is settled first. A screen and a
        // byte cursor have to name the same boundary, so an attachment joining while the parser is
        // mid-sequence is served a projection and moves to forwarding when a boundary arrives.
        // This attachment is named as the one installing, because a join is a fresh start whatever
        // it was being served a moment ago: an attachment that is already forwarding and asks for
        // a screen is asking to begin again, and beginning again has to meet a boundary.
        self.settle_forwarding(Some(attachment_id));
        if self.presentation_of(attachment_id) == crate::output::Presentation::Projected {
            // The screen is settled here, before this attachment has a queue, and whatever that
            // released is delivered to the attachments that were already watching. Settling inside
            // the snapshot instead would let this client's snapshot swallow a character that was
            // owed to another.
            self.deliver(crate::projection::Filtered::default());
            // Its own screen is state, and it goes through the queue like every other delivery, so
            // that it is charged to this subscriber's bound rather than written around it. That
            // happens in `install_projection`, once the queue exists.
            return Ok(Joined {
                cursor: self.history.next_cursor(),
                bytes: Vec::new(),
            });
        }
        let (cursor, bytes) = self.restoration(attachment_id)?;
        Ok(Joined { cursor, bytes })
    }

    /// Queues the screen a projected attachment joins on, through its own subscription.
    ///
    /// Called after the subscription exists, because the events are charged to that subscriber's
    /// queue: a screen written around the queue is a screen a client with an eight-kilobyte bound
    /// could be sent several megabytes of. They are the first thing in the queue, so they are still
    /// the first thing the client receives.
    ///
    /// A direct attachment is a no-op here: its screen is the bytes [`Session::join`] returned.
    ///
    /// # Errors
    ///
    /// Returns an error when the attachment is unknown or the engine's state cannot be spelled on
    /// the wire.
    pub fn install_projection(&mut self, attachment_id: AttachmentId) -> Result<()> {
        if self.presentation_of(attachment_id) != crate::output::Presentation::Projected {
            return Ok(());
        }
        let dimensions = self.attachment_dimensions(attachment_id)?;
        let oldest = self.history.oldest_retained_cursor();
        // Forgetting first is what makes this an install rather than a continuation: whatever an
        // earlier subscription of this attachment was left holding is not what it is about to be
        // sent.
        self.projections.forget(attachment_id);
        let _ = self.publish_projection(attachment_id, dimensions, None, oldest);
        Ok(())
    }

    /// What the smallest screen this session can install on one attachment costs its send queue.
    ///
    /// Every message of the installation, not the largest one: a client holding some of them holds
    /// no screen. It is what [`Self::subscribe_within`] refuses a smaller queue against, and it
    /// changes nothing about the session.
    ///
    /// # Errors
    ///
    /// Returns an error when the attachment is unknown, or when the engine's state cannot be
    /// spelled on the wire.
    pub fn minimum_projection_install(&self, attachment_id: AttachmentId) -> Result<usize> {
        let dimensions = self.attachment_dimensions(attachment_id)?;
        self.engine.minimum_projection_install(
            self.window_of(attachment_id, dimensions),
            self.content_scope(attachment_id),
        )
    }

    /// The retained row one attachment's window starts at, or `None` for the live screen.
    #[must_use]
    pub fn history_window(&self, attachment_id: AttachmentId) -> Option<i64> {
        self.attachments.history_top_row(attachment_id)
    }

    /// What one attachment is looking through: its own size, where its window sits, its first
    /// column and the revision of that window.
    fn window_of(
        &self,
        attachment_id: AttachmentId,
        dimensions: Dimensions,
    ) -> crate::projection::Window {
        self.attachments
            .window(attachment_id, dimensions)
            .unwrap_or(crate::projection::Window::live(dimensions))
    }

    /// Returns one attachment's own dimensions, falling back to the session's canonical geometry.
    fn attachment_dimensions(&self, attachment_id: AttachmentId) -> Result<Dimensions> {
        Ok(self
            .attachments
            .own_dimensions(attachment_id)
            .ok_or_else(|| WorkerError::UnknownAttachment {
                attachment: attachment_id.to_string(),
            })?
            .unwrap_or_else(|| self.attachments.geometry().dimensions))
    }

    /// Records where this session's initial palette came from.
    ///
    /// Section 8 fixes the palette at creation and forbids succession from changing it, so this is
    /// called once, before the session has produced anything. Every snapshot then carries the
    /// provenance, so a client can say where the colours it is drawing came from.
    ///
    /// # Errors
    ///
    /// Returns an error once the session has produced output.
    pub fn set_initial_palette(&mut self, choice: crate::snapshot::PaletteChoice) -> Result<()> {
        self.engine.set_initial_palette(choice)
    }

    /// Says where the variables the root shell is started with came from, which a summary of the
    /// session then carries, the one written when the shell starts included.
    pub const fn set_environment_sources(
        &mut self,
        sources: kr_protocol::session::SessionEnvironmentSources,
    ) {
        self.environment_sources = Some(sources);
    }

    /// Holds the session's start to the terms the daemon accepted it under, and says that the root
    /// process is a command the host started the session to run when it is, which every summary of
    /// the session then carries, the first one written at launch among them.
    ///
    /// A process is created only if the machine's continuous clock has not reached the moment the
    /// terms name and, for a command, the directory it runs in exists, both read immediately
    /// before the process is created. A start that the terms hold to a chain of directory
    /// identities is refused, with its reason, unless the directory it opens has that chain.
    pub fn start_under(&mut self, terms: StartTerms) {
        if terms.root_is_command {
            self.root = Some(kr_protocol::session::SessionRoot::Command);
        }
        self.start_terms = terms;
    }

    /// Where the session's palette came from.
    #[must_use]
    pub fn palette_source(&self) -> kr_term::palette::PaletteSource {
        self.engine.palette_source()
    }

    /// Records whether the screen an attachment was just given carried everything the raw stream
    /// needs.
    ///
    /// Nothing is silently lost: the renderer counts every omission, and what it counted decides
    /// how the attachment that was given the screen is served from here, which is what the
    /// attachment's presentation and its reason report.
    fn note_restoration(
        &mut self,
        attachment_id: AttachmentId,
        restoration: &crate::render::Restoration,
    ) {
        // What this screen could not carry decides how the attachment that was given it is served
        // from here: a terminal that continues the raw stream from a screen missing the state the
        // application is about to address shows something the session does not have.
        self.attachments
            .note_restoration(attachment_id, restoration.carried.continues_the_stream());
    }

    /// Returns the terminal engine's rate-limited diagnostic totals.
    #[must_use]
    pub fn terminal_diagnostics(&self) -> Vec<(kr_term::diag::DiagnosticKind, u64)> {
        self.engine.diagnostics()
    }

    /// Adds an attachment.
    ///
    /// # Errors
    ///
    /// Returns an error when the session is closed or the request is not valid.
    pub fn attach(
        &mut self,
        params: &SessionAttachParams,
        granted: CanonicalSet<AttachmentCapability>,
        attachment_id: AttachmentId,
    ) -> Result<SessionAttachResult> {
        self.require_running()?;
        let previous = self.attachments.geometry();
        let change = self.attachments.attach(
            params,
            granted.contains(&AttachmentCapability::Geometry),
            attachment_id,
            kr_ipc::now_ms(),
        )?;

        if change.resize_required
            && let Err(error) = self.resize_canonical(change.state.dimensions)
        {
            // The kernel refused the size, so the attachment never happened. The table and the
            // geometry both go back to exactly what they were, epoch included: a refused change
            // that left the epoch moved would invalidate every client's next request over
            // something that did not happen.
            let _ = self.attachments.detach(attachment_id);
            self.attachments.restore_geometry(&previous);
            return Err(error);
        }
        if change.resize_required {
            // The size moved, so every client's screen is at the old one. The table already holds
            // this attachment and its window, so each screen is drawn for the window it belongs to.
            self.reinstall_every_subscriber(ProjectionResetReason::Geometry);
        }
        // Whether this attachment may forward depends on where the parser stands, which is a fact
        // about this moment rather than about the attachment. It is settled here so the answer the
        // attach reports is the answer the session will act on, rather than one that changes
        // between the attach and the subscription. This attachment has nothing to continue from,
        // so it is the one installing.
        self.settle_forwarding(Some(attachment_id));
        // What the input path checks a keystroke against, and what the summary below says. It has
        // one owner, the input domain. Recorded once the attachment is certain to stay, and before
        // anything can name it.
        self.input.lock().grant(attachment_id, granted.clone());
        let attachment = self
            .attachments
            .summary(attachment_id, granted)
            .expect("the attachment was just added");
        Ok(SessionAttachResult {
            attachment,
            geometry: change.state,
            output_cursor: U64::new(self.history.next_cursor()),
        })
    }

    /// Records that the terminal an attachment presents takes no clipboard writes.
    ///
    /// A clipboard write the application asks for while that attachment holds the input lease is
    /// then a durable host event of its own kind and is sent to nobody. It narrows what this
    /// attachment is sent and nothing else: another attachment is never given what this one
    /// declines, and every other effect still reaches it.
    pub fn decline_clipboard_writes(&mut self, attachment_id: AttachmentId) {
        self.attachments.decline_clipboard_writes(attachment_id);
    }

    /// Returns the attachment the capability one accepted line holds names.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::AmbiguousDetach`] when the token is not this line's, when the line
    /// it belonged to has gone, or when the attachment it named has already left.
    pub fn detach_for_token(&self, presented: &str) -> Result<AttachmentId> {
        let named = self
            .input
            .lock()
            .fence()
            .and_then(|driver| driver.detach_for_token(presented));
        let Some(attachment_id) = named else {
            return Err(WorkerError::AmbiguousDetach {
                detail: STALE_TOKEN.to_owned(),
            });
        };
        if self.attachments.get(attachment_id).is_none() {
            return Err(WorkerError::AmbiguousDetach {
                detail: format!(
                    "the attachment this line was typed in has already left; {DETACH_HINT}"
                ),
            });
        }
        Ok(attachment_id)
    }

    /// Returns the attachment the root editor accepted the current line from.
    ///
    /// This is the record a line's own capability names. It is reported for diagnostics and read
    /// by the suites; a detach resolves through [`Session::detach_for_token`], because holding
    /// the capability is what says a caller belongs to that line.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::AmbiguousDetach`] when no single attachment can be named: a mixed
    /// or unverifiable context, a session whose root editor has accepted nothing, and an origin
    /// whose terminal has already left.
    pub fn detach_origin(&self) -> Result<AttachmentId> {
        use kr_shell_integration::contract::fence::{AmbiguityReason, DetachTarget};

        let named = "name the one to detach with --attachment";
        let Some(target) = self
            .input
            .lock()
            .fence()
            .map(|driver| driver.detach_target())
        else {
            return Err(WorkerError::AmbiguousDetach {
                detail: format!(
                    "this session has no managed root editor, so it records no originating \
                     attachment; {named}"
                ),
            });
        };
        match target {
            DetachTarget::Attachment(attachment_id)
                if self.attachments.get(attachment_id).is_some() =>
            {
                Ok(attachment_id)
            }
            // The origin has already left. Nothing is owed to an attachment that has gone, and
            // guessing a survivor would detach a window nobody asked about.
            DetachTarget::Attachment(_) => Err(WorkerError::AmbiguousDetach {
                detail: format!(
                    "the attachment the root editor accepted this line from has already left; \
                     {named}"
                ),
            }),
            DetachTarget::Ambiguous(AmbiguityReason::MixedContext) => {
                Err(WorkerError::AmbiguousDetach {
                    detail: format!(
                        "the accepted line's input came from more than one attachment or epoch; \
                         {named}"
                    ),
                })
            }
            DetachTarget::Ambiguous(AmbiguityReason::Unverifiable) => {
                Err(WorkerError::AmbiguousDetach {
                    detail: format!(
                        "there was no valid fence when this line was accepted, so its originating \
                         attachment cannot be established; {named}"
                    ),
                })
            }
            DetachTarget::Ambiguous(AmbiguityReason::NoAcceptedCommand) => {
                Err(WorkerError::AmbiguousDetach {
                    detail: format!(
                        "this session's root editor has accepted no line, so there is no \
                         originating attachment; {named}"
                    ),
                })
            }
        }
    }

    /// Tells every attached view that may see it about one committed broker transition.
    ///
    /// This is the delivery half of section 12's fan-out. The broker decides what happened and in
    /// what order; this hands that to the views attached to the session the instance belongs to,
    /// one event each, in the order it is called. The event is charged against each subscriber's
    /// queue budget so a stalled view resynchronises rather than holding native traffic.
    ///
    /// A view held to a grant's history scope is told only what section 10's filter lets it see,
    /// decided here before anything is queued for it, so what that view is sent is numbered as
    /// densely as what any other view is sent. `resource` is what the broker holds about the
    /// resource the event is about, read before this session was locked: what it is now and when
    /// it was recorded. `None` is a resource the broker could not read, which reaches only the
    /// views that were already shown it. A view that subscribed with no scope is told every
    /// transition.
    pub fn publish_agent_resource(
        &mut self,
        event: &kr_protocol::projection::AgentResourceEvent,
        resource: Option<&kr_protocol::gateway::PendingResource>,
    ) {
        let cost = crate::snapshot::wire::measure(event).map_or(256, |cost| cost.bytes);
        let oldest = self.history.oldest_retained_cursor();
        let cursor = self.history.next_cursor();
        for attachment_id in self.hub.subscribers() {
            if let Some(view) = self.resource_views.get_mut(&attachment_id)
                && !view.admits(event, resource)
            {
                continue;
            }
            if self
                .hub
                .publish_agent_resource(attachment_id, cursor, event.clone(), cost, oldest)
            {
                self.projections.forget(attachment_id);
            }
        }
    }

    /// Tells every attached view to resynchronise.
    pub fn resync_all_views(&mut self, reason: kr_protocol::recovery::ResyncReason) {
        let oldest = self.history.oldest_retained_cursor();
        let cursor = self.history.next_cursor();
        self.hub.require_resync_all(reason, cursor, oldest);
        for id in self.hub.subscribers() {
            self.projections.forget(id);
        }
    }

    /// Removes an attachment, releasing whatever it held.
    ///
    /// # Errors
    ///
    /// Returns an error when the attachment is unknown, and [`WorkerError::PreconditionFailed`],
    /// with nothing removed, when the barrier names a position of the live epoch that has not
    /// been reached.
    pub fn detach(
        &mut self,
        attachment_id: AttachmentId,
        after: Option<&InputBarrier>,
    ) -> Result<SessionDetachResult> {
        self.detach_counting(attachment_id, after, 0)
    }

    /// Removes an attachment as [`Self::detach`] does. `departed` is what the root editor's
    /// machine discarded of the attachment's held keys before this call, when the removal is the
    /// machine's own order: the lease's end counts it, and the carried count already holds it.
    fn detach_counting(
        &mut self,
        attachment_id: AttachmentId,
        after: Option<&InputBarrier>,
        departed: u64,
    ) -> Result<SessionDetachResult> {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        // The position is checked first, in the hold that does the removals, so a refusal has no
        // effect. A stale epoch proceeds: a detach does not depend on the lease.
        if let Some(barrier) = after {
            input.check_position(attachment_id, barrier)?;
        }
        self.content_scopes.remove(&attachment_id);
        self.resource_views.remove(&attachment_id);
        self.live_views.remove(&attachment_id);
        input.forget_attachment(attachment_id);
        // Undelivered input from the removed attachment goes with it; nothing is replayed. A paste
        // it had open is closed first, so the application is not left inside a bracketed paste
        // whose source has gone.
        let held = input.holder() == Some(attachment_id);
        let ending_epoch = input.epoch();
        let discarded_queue = input.release_attachment(attachment_id);
        let mut fenced = 0;
        if held {
            let framing = input.close_framing_for_takeover();
            let prefix = framing.discarded_prefix.len() as u64;
            let ended = self.end_lease(&mut input, discarded_queue.saturating_add(prefix));
            input.count_in_ending(departed);
            fenced = discarded_queue
                .saturating_add(prefix)
                .saturating_add(ended.left)
                .saturating_add(departed);
            // The source of this input has gone, which is the loss section 8 asks to be reported.
            // The attachment that is leaving has no answer left to read it in, so it is carried to
            // whoever takes the keys next.
            input.carry_interrupted(
                discarded_queue,
                &ended,
                &framing,
                Self::delivered_paste_was_ours(&ended, ending_epoch),
            );
        } else {
            self.note_lease_holder(&mut input);
        }
        // The machine discards whatever it was holding for this attachment, invalidates a fence
        // that named it, and ends the reader's wait for a key that can never arrive. What it holds
        // for the holder is dropped here and no lease change acknowledges it, so it is counted in
        // the end of the lease that this call has just begun.
        let mut owed = Vec::new();
        let mut dropped = 0;
        if let Some(driver) = input.fence_mut() {
            let effects = driver.attachment_removed(attachment_id);
            dropped = effects.unacknowledged_discard();
            owed = input.apply_effects_at_an_end(effects).owed;
        }
        if held {
            fenced = fenced.saturating_add(dropped);
        }
        let mut input = if owed.is_empty() {
            input
        } else {
            // What the first stimulus left for the session is carried out before the second is
            // put to the machine, as it was when one pass handled each in turn. The lease has
            // already ended and its fence is out, so a keystroke in between finds no holder.
            // The end of the lease is told to its lane when the machine's share is counted, in the
            // hold below, so the notice carries the whole count.
            input.defer_ending();
            drop(input);
            self.carry_out(owed, &mut FenceOutcome::default());
            owed = Vec::new();
            shared.lock()
        };
        if held {
            let (carried, more) = input.note_lease_change(0);
            input.carry_bytes(carried);
            fenced = fenced.saturating_add(carried);
            owed.extend(more);
        }
        drop(input);
        self.carry_out(owed, &mut FenceOutcome::default());
        self.pump_replies();
        self.hub.detached(attachment_id);
        self.projections.forget(attachment_id);
        // The handoff this attachment was waiting on goes with it. An attachment that left while a
        // sequence was still arriving would otherwise leave an entry nothing ever visits again.
        self.forwarding_held.remove(&attachment_id);
        let previous = self.attachments.geometry();
        let change = self.attachments.detach(attachment_id)?;
        if change.resize_required
            && self.state().is_running()
            && let Err(error) = self.resize_canonical(change.state.dimensions)
        {
            // The attachment is gone either way — it asked to leave — but the geometry it would
            // have handed on is not moved when the kernel refuses the size.
            self.attachments.restore_geometry(&previous);
            return Err(error);
        }
        if change.resize_required && self.state().is_running() {
            // Succession moved the size, so every remaining client's screen is at the old one.
            // After the table, because the screen each is given is drawn for the window it has.
            self.reinstall_every_subscriber(ProjectionResetReason::Geometry);
        }
        Ok(SessionDetachResult {
            attachment_id,
            geometry: change.state,
            remaining: U64::new(self.attachments.len() as u64),
            fenced_bytes: Some(U64::new(fenced)),
        })
    }

    /// Records an attachment's own dimensions, where its window sits and its first column.
    ///
    /// The answer names the revision the report left the window at. A report that moved the
    /// window has its screen queued on the attachment's own subscription here, under this lock and
    /// so before the answer exists; one that changed the size or the presentation tells the
    /// subscription to resynchronise, and the next subscription's first screen is drawn for the
    /// window as it stands then; one that changed nothing is answered with the revision the window
    /// already had, and nothing is sent.
    ///
    /// # Errors
    ///
    /// Returns an error when the attachment is unknown or the dimensions are not valid.
    pub fn viewport(
        &mut self,
        attachment_id: AttachmentId,
        dimensions: Dimensions,
        position: Option<kr_protocol::attachment::ViewportPosition>,
        column: u64,
    ) -> Result<crate::projection::Landed> {
        let before = self.presentation_of_attachment(attachment_id);
        let before_dimensions = self.attachments.own_dimensions(attachment_id).flatten();
        let before_window = self.attachments.window(attachment_id, dimensions);
        // The same two answers the dispatch asked for before it marked the effect. Asked again
        // because this is callable on its own, and because asking twice costs a measurement while
        // not asking costs a refusal nobody can read.
        self.window_refusal(attachment_id, dimensions, position)?;
        // Resolved against the session as it stands now: an offset above the live screen is a
        // place, and the row it names is what the attachment holds from here.
        let anchor = self.engine.resolve_position(position, dimensions);
        let column = self.engine.resolve_column(column, dimensions);
        let moved =
            before_window.is_none_or(|window| window.anchor != anchor || window.column != column);
        let (mut presentation, mut presentation_reason) =
            self.attachments
                .viewport(attachment_id, dimensions, anchor, column)?;
        // The terminal is on the stream when the hub sends it the application's bytes, which is
        // not the same as the table saying so: a terminal told to begin again is sent nothing
        // until it subscribes, and one that has not subscribed yet is sent nothing at all.
        let resynchronising = self.hub.is_resynchronising(attachment_id);
        let on_the_stream = self.hub.presentation_of(attachment_id)
            == Some(crate::output::Presentation::Direct)
            && !resynchronising;
        if (moved || before_dimensions != Some(dimensions) || resynchronising)
            && !on_the_stream
            && matches!(
                presentation_reason,
                None | Some(
                    kr_protocol::attachment::PresentationReason::RestorationIncomplete
                        | kr_protocol::attachment::PresentationReason::AwaitingParserBoundary
                )
            )
            && self.content_scope(attachment_id).shows_the_other_buffer()
        {
            // What the last screen could not carry says nothing about the one this window is drawn
            // next, and a screen that was carried when it was drawn can have changed since. A
            // terminal that is the session's size again, or back on the live screen, was not on
            // the stream, and has only this left to keep it off it, so the answer is asked of the
            // screen the session holds now and the report says what it found. So is a terminal the
            // session has told to begin again, whatever window it repeats: the screen it will be
            // drawn is the session's as it is now, and what its table holds is about the last one.
            // A terminal the hub is sending the application's bytes is left out whatever its
            // stored window says: every byte that changed its screen reached it. A caller that is
            // not drawn the whole screen is left out because it was asked when its scope was
            // recorded, and no screen it is drawn can carry everything.
            self.ask_restoration(attachment_id, dimensions);
            (presentation, presentation_reason) =
                self.attachments
                    .viewport(attachment_id, dimensions, anchor, column)?;
        }
        let window_revision = self
            .attachments
            .window(attachment_id, dimensions)
            .map_or(0, |window| window.revision);
        // A window that changed size is looking at a different part of the grid, and one that
        // changed presentation is being served a different thing altogether. Either way what it
        // holds is no longer continuous with what it is about to be sent, so it is told now rather
        // than on the next byte the application happens to write - which for an idle session may
        // be never, and the person would sit looking at a screen drawn for another size.
        // A presentation that changed needs a fresh screen, and so does a viewport whose window
        // moved: what it is drawn is clipped to that window. A report that repeated the size the
        // attachment already had changed nothing, and stopping its output to redraw the same screen
        // would make an idle client that reports its size on a timer never see anything else.
        let no_longer_continuous = before != Some(presentation)
            || (presentation == TerminalPresentationMode::Viewport
                && before_dimensions != Some(dimensions));
        if no_longer_continuous {
            let next = self.history.next_cursor();
            let oldest = self.history.oldest_retained_cursor();
            self.hub
                .require_resync(attachment_id, ResyncReason::ProjectionReset, next, oldest);
        } else if moved {
            // The window moved without the terminal changing. Nothing about the session changed
            // either, so there is nothing for the client to ask again for: the pages that cover
            // where it is now looking are queued through its own subscription, charged to its own
            // bound, exactly as the first screen was.
            self.install_projection(attachment_id)?;
        }
        Ok(crate::projection::Landed {
            presentation,
            presentation_reason,
            position: anchor.position(),
            column: u64::from(column),
            window_revision,
        })
    }

    /// Returns how one attachment is currently being shown the session, without changing anything.
    fn presentation_of_attachment(
        &mut self,
        attachment_id: AttachmentId,
    ) -> Option<TerminalPresentationMode> {
        self.attachments
            .set_carryable(self.engine.direct_is_carryable());
        self.attachments.presentation_mode(attachment_id)
    }

    /// Adds or withdraws a geometry claim.
    ///
    /// # Errors
    ///
    /// Returns an error when the attachment is unknown or may not claim geometry.
    pub fn configure(
        &mut self,
        attachment_id: AttachmentId,
        claim_geometry: bool,
    ) -> Result<GeometryState> {
        let previous = self.attachments.geometry();
        let change = self.attachments.configure(attachment_id, claim_geometry)?;
        if change.resize_required
            && self.state().is_running()
            && let Err(error) = self.resize_canonical(change.state.dimensions)
        {
            // A withdrawn claim stays withdrawn, because the attachment asked for that, but the
            // geometry it would have handed on is not moved when the kernel refuses the size, and
            // the size does not go back to an attachment that no longer claims it.
            self.attachments.restore_geometry(&previous);
            return Err(error);
        }
        if change.resize_required && self.state().is_running() {
            // The claim moved the size, so every client's screen is at the old one.
            self.reinstall_every_subscriber(ProjectionResetReason::Geometry);
        }
        Ok(change.state)
    }

    /// Changes the canonical geometry at the owner's request.
    ///
    /// # Errors
    ///
    /// Returns an error when the caller does not own the size, names a stale epoch, or asks for a
    /// geometry that violates a constraint.
    pub fn resize(
        &mut self,
        attachment_id: AttachmentId,
        dimensions: Dimensions,
        expected_epoch: u64,
    ) -> Result<GeometryState> {
        self.require_running()?;
        // Ask the kernel first. A table that recorded a size the terminal never took would leave
        // every attachment drawing at a geometry the application does not have.
        self.attachments
            .check_resize(attachment_id, dimensions, expected_epoch)?;
        self.resize_canonical(dimensions)?;
        let change = self
            .attachments
            .resize(attachment_id, dimensions, expected_epoch)?;
        // After the table, because the screen each client is given is drawn for the window that
        // client has and the owner's own window is one of the things that just changed.
        self.reinstall_every_subscriber(ProjectionResetReason::Geometry);
        Ok(change.state)
    }

    /// Hands size ownership to another eligible attachment.
    ///
    /// # Errors
    ///
    /// Returns an error when the target is unknown or not eligible, or the epoch is stale.
    pub fn transfer_geometry(
        &mut self,
        attachment_id: AttachmentId,
        expected_epoch: u64,
    ) -> Result<GeometryState> {
        self.require_running()?;
        let previous = self.attachments.geometry();
        let change = self.attachments.transfer(attachment_id, expected_epoch)?;
        if change.resize_required {
            if let Err(error) = self.resize_canonical(change.state.dimensions) {
                // The transfer is undone, owner and epoch together: a half-completed handover would
                // leave the session with an owner whose size it never took.
                self.attachments.restore_geometry(&previous);
                return Err(error);
            }
            // The new owner's size is the session's now, so every client's screen is at the old
            // one. After the transfer, because each screen is drawn for the window its client has.
            self.reinstall_every_subscriber(ProjectionResetReason::Geometry);
        } else {
            // The size did not move, so nothing above resynchronised anybody - and every
            // attachment's picture of who owns the size and at which epoch has still changed.
            // Section 8 requires them to be told atomically, so they are told here, inside the same
            // locked step that moved the ownership, and the snapshot each one then asks for carries
            // the committed owner and epoch.
            self.require_resync_of_every_subscriber();
        }
        Ok(change.state)
    }

    /// Takes the input lease for an attachment.
    ///
    /// # Errors
    ///
    /// Returns an error when the session is closed or the attachment is unknown.
    pub fn acquire_input(
        &mut self,
        attachment_id: AttachmentId,
        connection_id: ConnectionId,
        expected_epoch: Option<u64>,
    ) -> Result<InputAcquireResult> {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        if !input.state().is_running() {
            return Err(WorkerError::SessionClosed);
        }
        if self.attachments.get(attachment_id).is_none() {
            return Err(WorkerError::UnknownAttachment {
                attachment: attachment_id.to_string(),
            });
        }
        if let Some(expected) = expected_epoch
            && expected != input.epoch()
        {
            return Err(WorkerError::LeaseLost);
        }
        self.input_compatible(attachment_id)?;

        // An interrupted paste is closed before the new lease writes, so the application never
        // sees a paste finished under a different actor.
        let framing = input.close_framing_for_takeover();
        // Read before the lease moves: it is the ending lease's answer, not the new one's.
        let ending_epoch = input.epoch();
        let discarded_queue = input.acquire(attachment_id, connection_id);
        // The lease ends and what it left behind is counted in one step, on the boundary the writer
        // takes for every write: no byte of this lease's can be written after it, and none was
        // being written while it was counted. Taking the counter rather than reading it is what
        // makes the answer that lease's own: the next takeover starts from zero and cannot report
        // these bytes again.
        let prefix = framing.discarded_prefix.len() as u64;
        let ended = self.end_lease(&mut input, discarded_queue.saturating_add(prefix));
        let mut discarded = ended.left;
        discarded += discarded_queue;
        discarded += prefix;
        // A paste is reported as closed when one was open in the stream this lease accepted, or
        // when one is open at the application: the writer keeps the second, because a terminator
        // the framer accepted may have been queued behind a writer that never wrote it.
        let mut closed_open_paste =
            framing.terminator.is_some() || Self::delivered_paste_was_ours(&ended, ending_epoch);
        // Plus whatever a lease the host ended by itself left behind. It had no answer of its own
        // to be reported in, so it is reported here, once, and then it is nobody's any more.
        let carried = input.take_interrupted();
        discarded = discarded.saturating_add(carried.bytes);
        closed_open_paste |= carried.closed_open_paste;
        // The root editor's machine is told the lease has moved. It adds whatever it was holding
        // for the previous epoch to the count, cancels an incomplete reader operation and starts
        // the fence exchange; the takeover itself stands whatever the reader says about it.
        let (discarded, owed) = input.note_lease_change(discarded);
        let lease = input.lease();
        drop(input);
        self.carry_out(owed, &mut FenceOutcome::default());
        // Nothing is queued for the terminator here. The writer closes a paste the application is
        // actually inside, before anything from the new lease reaches it; queueing a correction
        // under the old lease is what let one be discarded with it.
        self.pump_replies();
        Ok(InputAcquireResult {
            lease,
            discarded_bytes: U64::new(discarded),
            closed_open_paste,
        })
    }

    /// Releases the lease held by this attachment, and returns the lease and how many bytes the
    /// release discarded.
    ///
    /// A release that carries a barrier is applied only when the typing the barrier counts has
    /// been accepted, checked in the hold that applies it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::LeaseLost`] when the caller does not hold it at that epoch, which
    /// is also the answer for an epoch that has ended whatever the barrier says, and
    /// [`WorkerError::PreconditionFailed`] when the epoch is live and its position is not reached.
    pub fn release_input(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        after: Option<&InputBarrier>,
    ) -> Result<(InputLeaseState, u64)> {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        let (owed, fenced) = self.release_input_locked(&mut input, attachment_id, epoch, after)?;
        let lease = input.lease();
        drop(input);
        self.carry_out(owed, &mut FenceOutcome::default());
        self.pump_replies();
        Ok((lease, fenced))
    }

    /// Releases the lease under the input domain the caller already holds, and returns the steps
    /// the root editor's machine asked for that need this session once the domain is let go.
    fn release_input_locked(
        &mut self,
        input: &mut InputDomain,
        attachment_id: AttachmentId,
        epoch: u64,
        after: Option<&InputBarrier>,
    ) -> Result<(Vec<crate::fence::Step>, u64)> {
        // The holder is checked first, as the release itself does: a view that no longer holds the
        // keys has no position to wait for and is told so.
        if let Some(barrier) = after {
            if input.holder() != Some(attachment_id) || input.epoch() != epoch {
                return Err(WorkerError::LeaseLost);
            }
            input.check_position(attachment_id, barrier)?;
        }
        let ending_epoch = input.epoch();
        let discarded_queue = input
            .release(attachment_id, epoch)
            .ok_or(WorkerError::LeaseLost)?;
        // A paste this lease opened is closed as it goes. Leaving it open would put the
        // application into a bracketed paste that nothing was ever going to end, so the next
        // keystroke would arrive inside somebody else's paste. The writer supplies the terminator,
        // because it is the only thing that knows whether the application ever saw the start.
        let framing = input.close_framing_for_takeover();
        // What this lease handed over and the writer has not written goes with it, counted on the
        // same boundary that stopped the writer from touching it. The answer to a release is the
        // lease state, which has nowhere to say it, so it is carried to whoever takes the keys next
        // rather than dropped: an actor that let go of the keys still interrupted whatever it had
        // not delivered.
        let prefix = framing.discarded_prefix.len() as u64;
        let ended = self.end_lease(input, discarded_queue.saturating_add(prefix));
        input.carry_interrupted(
            discarded_queue,
            &ended,
            &framing,
            Self::delivered_paste_was_ours(&ended, ending_epoch),
        );
        // Nobody is being told about this one, so what the machine was holding is carried with the
        // rest until an acquire has an answer to report it in.
        let (held, owed) = input.note_lease_change(0);
        input.carry_bytes(held);
        let fenced = discarded_queue
            .saturating_add(prefix)
            .saturating_add(ended.left)
            .saturating_add(held);
        Ok((owed, fenced))
    }

    /// Takes the input lease away from a caller acting under a grant, with whatever it had not
    /// delivered, and installs the authority revision that did it, as one step.
    ///
    /// Section 10's input fence is what a revocation needs here. Input the worker accepted can sit
    /// in the lease's queue while the application is not taking bytes, so an acknowledgement that
    /// only fenced *admitted intents* would let keystrokes admitted under the replaced authority
    /// reach the application afterwards. Releasing the lease discards them on the same boundary
    /// the writer takes, which is the step a takeover already uses. The revision is installed in
    /// the same hold of the input domain, so no keystroke is accepted between the lease going and
    /// the revision that took it.
    ///
    /// `only` says whose authority ended. A revision acknowledgement names the grants and devices
    /// the revision withdrew, when the daemon can say and this worker has missed no revision
    /// before it: the lease of a caller acting under none of them is left alone, because its
    /// authority is its own. Otherwise every lease held under a grant is fenced. A grant that ran
    /// out knows exactly which attachment it belonged to, and fences nothing else: another caller
    /// may hold the lease by then.
    ///
    /// Either way the caller acquires the lease again on its next request, under the authority now
    /// in force; the local owner's lease is untouched, because no revision and no grant replaces
    /// the operating-system identity behind it.
    pub fn fence_granted_input(
        &mut self,
        only: GrantedInput<'_>,
        install: Option<kr_protocol::ids::AuthorityRevision>,
    ) {
        self.fence_granted_input_lease(only, install);
        // The size is the other thing a caller holds under a grant that a revision withdraws, and
        // it goes in the same hold, before the worker acknowledges the revision.
        if let GrantedInput::Within(reach) = only {
            self.release_size_within(reach);
        }
    }

    /// Takes the size from every caller made under authority `reach` names that claims it.
    ///
    /// A claim is withdrawn through the session's own [`Self::configure`], so the size passes to
    /// the oldest remaining eligible claim, the terminal is resized to that claim's window, and
    /// every view is told. The claims that do not own the size go first and the owner's last, so
    /// that the session is resized once, to a claim the revision did not name. The caller claims
    /// the size again when it is authorised to: a withdrawn claim does not come back by itself,
    /// which is the difference between the size and an input lease that is acquired on the next
    /// request.
    ///
    /// A resize the terminal refuses leaves the claim withdrawn and the size unowned
    /// ([`Self::configure`]), which is what the revision asked for, so the refusal is not the
    /// fence's.
    fn release_size_within(&mut self, reach: &kr_protocol::worker::RevisionReach) {
        let owner = self.attachments.geometry().owner.0;
        let mut named: Vec<AttachmentId> = {
            let input = self.input.lock();
            self.attachments
                .iter()
                .filter(|attachment| {
                    attachment.claim_geometry
                        && input.granted_attachment_within(attachment.id, reach)
                })
                .map(|attachment| attachment.id)
                .collect()
        };
        named.sort_by_key(|id| Some(*id) == owner);
        for attachment_id in named {
            let _ = self.configure(attachment_id, false);
        }
    }

    fn fence_granted_input_lease(
        &mut self,
        only: GrantedInput<'_>,
        install: Option<kr_protocol::ids::AuthorityRevision>,
    ) {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        let mut owed = Vec::new();
        if let Some(holder) = input.holder() {
            let to_fence = match only {
                GrantedInput::Lease {
                    attachment_id,
                    epoch,
                } => {
                    attachment_id == holder
                        && epoch == input.epoch()
                        && input.holds_granted_attachment(holder)
                }
                GrantedInput::Within(reach) => input.granted_attachment_within(holder, reach),
            };
            if to_fence {
                let epoch = input.epoch();
                if let Ok((steps, _)) = self.release_input_locked(&mut input, holder, epoch, None) {
                    owed = steps;
                }
            }
        }
        if let Some(revision) = install {
            input.install_revision(revision);
        }
        drop(input);
        self.carry_out(owed, &mut FenceOutcome::default());
        self.pump_replies();
    }

    /// Ends the lease of `epoch` when it is still the lease in force: the writer dropped a batch
    /// of it at its authority's deadline. The end discards what the writer still holds of it, the
    /// dropped batch with it, and reports that to the view that typed it, on its lane, or to
    /// whoever takes the keys next. A lease that has already moved is left alone.
    pub fn end_lease_whose_batch_expired(&mut self, epoch: u64) {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        let Some(holder) = input.holder() else {
            return;
        };
        if input.epoch() != epoch {
            return;
        }
        let owed = self
            .release_input_locked(&mut input, holder, epoch, None)
            .map(|(owed, _)| owed)
            .unwrap_or_default();
        drop(input);
        self.carry_out(owed, &mut FenceOutcome::default());
        self.pump_replies();
    }

    /// Does what a keystroke or the recogniser's timer could not do for itself, because it cannot
    /// take this session: carries out the steps the root editor's machine asked for, and lets out
    /// the replies the response lane owes now that the gate allows them.
    pub fn serve_the_pump(&mut self) {
        let owed = self.input.lock().take_owed();
        self.carry_out(owed, &mut FenceOutcome::default());
        self.pump_replies();
    }

    /// Accepts ordered input for the pseudo-terminal.
    ///
    /// The bytes are forwarded unchanged. Nothing here decodes, re-encodes or normalises them; the
    /// only thing the worker tracks is where a bracketed paste begins and ends.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::LeaseLost`] for a stale epoch or a caller that does not hold the
    /// lease, an invalid-argument failure when the sequence does not follow,
    /// [`WorkerError::InputRoomFull`] when the application is not reading and what waits for it is
    /// at a bound, [`WorkerError::PreconditionFailed`] while a managed session takes no external
    /// input, and [`WorkerError::SessionClosed`] or an unavailable resource when the session takes
    /// no input or its terminal has gone. A refused write takes no sequence number, except when the
    /// session is closing and refuses after the recogniser has the bytes: it takes no more input.
    pub fn write_input(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        sequence: u64,
        bytes: &[u8],
        authority_deadline_boot_ms: Option<u64>,
        now: Instant,
    ) -> Result<InputAccepted> {
        self.write_input_until(
            attachment_id,
            epoch,
            sequence,
            bytes,
            InputAuthority {
                boot_ms: authority_deadline_boot_ms,
                utc_ms: None,
            },
            now,
        )
    }

    /// As [`Self::write_input`], for bytes whose authority ends at both of two moments: on the
    /// machine's continuous clock and in UTC. The writer checks each before every piece it offers
    /// the terminal, so a batch that waits for the application is not written after either.
    ///
    /// # Errors
    ///
    /// As [`Self::write_input`].
    pub fn write_input_until(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        sequence: u64,
        bytes: &[u8],
        authority: InputAuthority,
        now: Instant,
    ) -> Result<InputAccepted> {
        let Accepted { accepted, owed, .. } =
            self.input
                .lock()
                .accept(attachment_id, epoch, sequence, bytes, authority, now)?;
        self.carry_out(owed, &mut FenceOutcome::default());
        // A paste that has just closed, or a frame that has just completed, opens the gate the
        // response lane was waiting on. An application that asked a question during one of those
        // and then sat still would otherwise wait for its answer until the next byte of output.
        self.pump_replies();
        Ok(accepted)
    }

    /// Writes the path of an uploaded file to the terminal as one paste, for the holder of the
    /// keys, under authority that ends at `authority`, and takes no number of the holder's stream.
    ///
    /// `next_sequence` is the position the caller says its next frame carries: the paste is
    /// refused unless that is the one the worker expects, in either direction. The answer is the
    /// receiver on which the terminal's writer says what became of the batch, which is not known
    /// when this returns.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Paste`] with the reason for a lease or holder that is not the
    /// caller's, a position that differs, an application that has not asked for bracketed paste,
    /// a frame of keys or a paste that is not finished, and a room that is full. A session that
    /// is closed or whose terminal has gone is refused as [`Self::write_input`] refuses it.
    pub fn paste_path(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        next_sequence: u64,
        path: &PastePath,
        authority: InputAuthority,
        now: Instant,
    ) -> Result<tokio::sync::oneshot::Receiver<Delivered>> {
        let PasteAccepted {
            accepted: Accepted { owed, .. },
            settled,
        } = self.input.lock().paste_path(
            attachment_id,
            epoch,
            next_sequence,
            path,
            authority,
            now,
        )?;
        self.carry_out(owed, &mut FenceOutcome::default());
        self.pump_replies();
        Ok(settled)
    }

    /// Forwards a held delimiter prefix whose deadline has passed.
    ///
    /// The timer runs whether or not more input arrives, so a lone Escape is never waiting for
    /// another keystroke.
    pub fn expire_paste_prefix(&mut self, now: Instant) -> usize {
        let (expired, owed) = self.input.lock().expire_paste_prefix(now);
        self.carry_out(owed, &mut FenceOutcome::default());
        // The held prefix has gone, so a frame that was open is closed and the response lane's
        // gate is open again.
        self.pump_replies();
        expired
    }

    /// Returns the deadline of a held delimiter prefix, if there is one.
    #[must_use]
    pub fn paste_deadline(&self) -> Option<Instant> {
        self.input.lock().paste_deadline()
    }

    /// Records that the application has enabled or disabled bracketed-paste mode.
    ///
    /// Turning it off with a mere delimiter prefix held releases those bytes at once: the framing
    /// they were being held for no longer exists, so waiting out a deadline that now guards nothing
    /// would delay a keystroke for no reason. A prefix held inside an open paste keeps waiting,
    /// because that paste still has to be closed before another actor writes.
    pub fn set_bracketed_paste(&mut self, enabled: bool) {
        let (owed, forwarded) = self.input.lock().set_bracketed_paste(enabled);
        self.carry_out(owed, &mut FenceOutcome::default());
        // The prefix has gone, so a frame that was open is closed and the response lane's gate is
        // open again.
        if forwarded {
            self.pump_replies();
        }
    }

    /// Returns whether a bracketed paste has been started and not yet ended.
    #[must_use]
    pub fn paste_open(&self) -> bool {
        self.input.lock().paste_open()
    }

    /// Sends the terminal's configured interrupt to the foreground process group.
    ///
    /// It takes the current lease and epoch, accepts no other action, and is not held behind a
    /// reader transition.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::LeaseLost`] when the caller does not hold the lease.
    pub fn interrupt(&mut self, attachment_id: AttachmentId, epoch: u64) -> Result<()> {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        // In a managed session the machine decides it: the current epoch and holder, the configured
        // native action and nothing else, and it bypasses the reader-transition hold because a held
        // interrupt would be no interrupt at all.
        if let Some(driver) = input.fence_mut() {
            let effects = driver.interrupt_requested(
                attachment_id,
                kr_protocol::ids::InputLeaseEpoch::new(epoch),
                kr_protocol::input::InterruptAction::NativeInterrupt,
            );
            let refused = effects.interrupt_refused;
            let interrupt = effects.interrupt();
            let owed = input.apply_effects(effects).owed;
            drop(input);
            self.carry_out(owed, &mut FenceOutcome::default());
            self.pump_replies();
            if let Some(fault) = refused {
                return Err(match fault {
                    kr_shell_integration::contract::fence::LeaseFault::SessionClosing => {
                        WorkerError::SessionClosed
                    }
                    kr_shell_integration::contract::fence::LeaseFault::LeaseLost
                    | kr_shell_integration::contract::fence::LeaseFault::NotHolder => {
                        WorkerError::LeaseLost
                    }
                });
            }
            if interrupt.is_none() {
                return Err(WorkerError::LeaseLost);
            }
            // The machine admitted it; whether the signal reached the foreground group is the
            // operating system's answer, and a caller that is told nothing would read a failure as
            // an interrupt that happened.
            return match self.interrupt_failed.take() {
                None => Ok(()),
                Some(detail) => Err(WorkerError::ResourceUnavailable { detail }),
            };
        }
        if input.holder() != Some(attachment_id) || input.epoch() != epoch {
            return Err(WorkerError::LeaseLost);
        }
        drop(input);
        // The terminal's own foreground group first, because that is what the interrupt key
        // reaches. The root shell's group is the fallback for a terminal that will not say.
        self.interrupt_foreground()
    }

    /// Takes the batches that may be written to the pseudo-terminal now, in the order they were
    /// queued.
    ///
    /// It stops at a published fence the bridge's writer has not written yet, while the machine
    /// still holds that fence, and leaves it and everything behind it queued. A reader takes what is
    /// on its endpoint before it acts on a key, and only what is already there, so a key that
    /// reached the shell ahead of the fence it was released under would be accepted without it: the
    /// line it made would run without the capability the fence exists to mint. This is the only way
    /// out of the queue, and every batch for the terminal, the host's own replies included, goes
    /// through the queue, so no batch reaches the terminal around a fence. The one thing the
    /// terminal's writer writes of its own accord is the terminator that closes a paste a lease
    /// that has ended left open; it belongs to input queued before that lease ended, and it goes
    /// ahead of the batch whose taking showed the writer the change.
    ///
    /// When the writer reports the fence written, its connection ends and the loss has been
    /// recorded, or the machine drops the fence, the next flush takes what was waiting.
    ///
    /// The batches are handed out plain. Nothing here writes them, so the room stays charged for
    /// what is taken until [`crate::testing::settle_written_input`] gives it back, as the terminal's
    /// writer gives back what it has written; the guard of each write goes as the batch is taken.
    ///
    /// No program of the product calls this: a harness that drives a session by hand, with no
    /// writer, takes the batches through [`crate::testing::take_pending_input`].
    pub(crate) fn take_pending_input(&mut self) -> Vec<InputBatch> {
        self.input
            .lock()
            .take_pending()
            .into_iter()
            .map(crate::input_room::Carried::into_batch_still_charged)
            .collect()
    }

    /// Returns how many batches wait in the queue for the terminal behind a published fence that
    /// still holds them back, for this host's own tests.
    ///
    /// It is what a test reads to know, on the step itself rather than by watching the terminal,
    /// whether keys have gone to the writer.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn waiting_for_fence(&self) -> usize {
        self.input.lock().waiting_for_fence()
    }

    /// Returns the epoch a batch must carry to still be written.
    ///
    /// Everything queued under an earlier epoch is stale. A takeover, a release, a detach or a
    /// close moves this, and the writer drops whatever it is still holding from before.
    #[must_use]
    pub fn input_fence(&self) -> u64 {
        self.input.lock().input_fence()
    }

    /// Subscribes an attachment to output.
    ///
    /// # Errors
    ///
    /// Returns an error when the attachment is unknown.
    pub fn subscribe(&mut self, attachment_id: AttachmentId) -> Result<OutputStream> {
        self.subscribe_within(attachment_id, self.config.send_queue_bytes)
    }

    /// Subscribes an attachment to output with its own queue bound.
    ///
    /// The bound is per peer, as section 9 describes it. A client that asks for less gets less,
    /// and nothing lets one client raise the bound for another.
    ///
    /// # Errors
    ///
    /// Returns an error when the attachment is unknown, and
    /// [`WorkerError::InvalidArgument`] when a projected attachment asks for a queue too small to
    /// hold the smallest screen this session can be installed with. That refusal is definite: a
    /// client cannot be sent part of a screen, so the alternative would be a resynchronisation it
    /// would answer by asking for the same screen again.
    pub fn subscribe_within(
        &mut self,
        attachment_id: AttachmentId,
        send_queue_bytes: usize,
    ) -> Result<OutputStream> {
        if self.attachments.get(attachment_id).is_none() {
            return Err(WorkerError::UnknownAttachment {
                attachment: attachment_id.to_string(),
            });
        }
        let limit = send_queue_bytes.clamp(1, self.config.send_queue_bytes);
        let presentation = self.presentation_of(attachment_id);
        if presentation == crate::output::Presentation::Projected {
            let minimum = self.minimum_projection_install(attachment_id)?;
            if limit < minimum {
                return Err(WorkerError::InvalidArgument(format!(
                    "a send queue of {limit} bytes cannot carry this session's screen: the \
                     smallest one it can be installed with is {minimum} bytes, and a client holding \
                     part of a screen holds none of it"
                )));
            }
        }
        Ok(self.hub.subscribe(attachment_id, limit, presentation))
    }

    /// Returns how one attachment is served: the raw stream, or the canonical grid as state.
    fn presentation_of(&mut self, attachment_id: AttachmentId) -> crate::output::Presentation {
        self.attachments
            .set_carryable(self.engine.direct_is_carryable());
        let projected = self
            .attachments
            .projected()
            .into_iter()
            .any(|(id, _)| id == attachment_id);
        if projected {
            crate::output::Presentation::Projected
        } else {
            crate::output::Presentation::Direct
        }
    }

    /// Decides which attachments may begin live byte forwarding right now.
    ///
    /// An attachment that is already forwarding is left alone: it is mid-stream and the rule is
    /// about *starting*. One the host would serve directly and that is not forwarding yet may only
    /// start where the parser stands on ground, because starting anywhere else would hand a
    /// physical terminal the middle of an escape sequence. Until a boundary arrives it is held, and
    /// section 8's 250 ms is the point at which the answer becomes "stay projected" rather than
    /// "wait": waiting longer would not make the stream safer, it would only delay the screen.
    fn settle_forwarding(&mut self, installing: Option<AttachmentId>) {
        let now_ms = self.engine.now_ms();
        self.attachments
            .set_carryable(self.engine.direct_is_carryable());
        let projected: std::collections::BTreeSet<AttachmentId> = self
            .attachments
            .projected()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        let boundary = self.engine.ground_boundary();
        for id in self.attachments.ids() {
            if projected.contains(&id) && !self.forwarding_held.contains_key(&id) {
                // The host is not serving this one directly at all, for a reason of its own: its
                // size, its profile, its stream or the screen it was given. There is no handoff.
                continue;
            }
            if self.hub.presentation_of(id) == Some(crate::output::Presentation::Direct)
                && !self.hub.is_resynchronising(id)
                && installing != Some(id)
                && !self.forwarding_held.contains_key(&id)
            {
                // Already forwarding, and continuing: the boundary rule is about the moment
                // forwarding *begins*, and this stream has not stopped. Three cases are not that.
                // A subscriber that has been told to resynchronise is waiting for a fresh screen;
                // one that is asking for a screen right now is beginning again from whatever it is
                // given; and one already waiting for a boundary is still waiting for it, whatever
                // it was being served when it asked. For all three the screen and the bytes after
                // it have to meet at a boundary like any other transition, so the exemption does
                // not apply.
                self.forwarding_held.remove(&id);
                self.attachments.hold_forwarding(id, false);
                continue;
            }
            if boundary.is_some() {
                self.forwarding_held.remove(&id);
                self.attachments.hold_forwarding(id, false);
                continue;
            }
            let handoff = self
                .forwarding_held
                .entry(id)
                .or_insert_with(|| kr_term::snapshot::LiveForwardingHandoff::start(now_ms));
            if handoff.poll(now_ms, None) == kr_term::snapshot::HandoffOutcome::StayProjected {
                // The window passed with the parser still mid-sequence. The attachment stays
                // projected, and the next boundary is what moves it, so the wait begins again
                // rather than being abandoned.
                *handoff = kr_term::snapshot::LiveForwardingHandoff::start(now_ms);
            }
            self.attachments.hold_forwarding(id, true);
        }
    }

    /// Returns whether one subscriber has been told to resynchronise and has not come back.
    ///
    /// The queue for a client that stopped reading fills, and the answer is this: the session keeps
    /// reading the terminal and the client is told to ask for a fresh screen. A test watches it to
    /// know when that moment has actually arrived, rather than waiting a while and assuming.
    #[must_use]
    pub fn is_resynchronising(&self, attachment_id: AttachmentId) -> bool {
        self.hub.is_resynchronising(attachment_id)
    }

    /// Returns whether one attachment is being held out of live byte forwarding.
    #[must_use]
    pub fn forwarding_held(&self, attachment_id: AttachmentId) -> bool {
        self.forwarding_held.contains_key(&attachment_id)
    }

    pub(crate) fn check_output(&self, length: usize) -> Result<()> {
        if self.recovered {
            return Err(WorkerError::PreconditionFailed {
                detail: "a recovered session cannot start another execution".to_owned(),
            });
        }
        let cursor = self.history.next_cursor();
        if self.engine.read_offset() != cursor || cursor.checked_add(length as u64).is_none() {
            return Err(WorkerError::ResourceUnavailable {
                detail: "terminal output cannot continue at the session cursor".to_owned(),
            });
        }
        Ok(())
    }

    /// Records output from the terminal, interprets it and delivers what each attachment may see.
    ///
    /// The write to the spool is made before this returns. The read loop uses
    /// [`Session::ingest_output_deferring_the_spool`], which leaves it to the caller.
    ///
    /// # Errors
    ///
    /// Refuses output for a recovered session or an inconsistent or exhausted cursor.
    pub fn ingest_output(&mut self, bytes: &[u8]) -> Result<Vec<AttachmentId>> {
        let (attachments, owed) =
            self.ingest_output_deferring_the_spool(bytes, self.output_read_mark())?;
        if let Some(write) = owed
            && !write.perform(bytes)
        {
            self.history.settle_spool_write();
        }
        Ok(attachments)
    }

    /// Records output from the terminal, interprets it and delivers what each attachment may see,
    /// and returns the write to the spool that is still owed instead of making it.
    ///
    /// This is the read loop's only entry point. It never waits for a client: a subscriber that
    /// cannot keep up is told to resynchronise and the loop continues.
    ///
    /// Three things happen to every batch, in this order:
    ///
    /// 1. **The raw stream is retained.** The history is the durable record of what the
    ///    application wrote, and the cursor every other part of the host quotes is a position in
    ///    it. Nothing the engine decides changes what is kept.
    /// 2. **The canonical grid consumes it.** A query is answered here and travels no further; a
    ///    bell, a clipboard write or a notification is routed to the one attachment holding the
    ///    input lease; a sequence the profile does not name is consumed rather than forwarded in
    ///    the hope that it is harmless.
    /// 3. **Each attachment is given what it can take.** A terminal of the session's own size is
    ///    handed the spans the engine says a terminal may take unchanged; a terminal of any other
    ///    size is drawn the canonical screen clipped to the size it has.
    ///
    /// The write to the spool is a call to the disk, and a disk that is busy with other work can
    /// keep it waiting as long as it likes. The read loop makes it with the session let go, so
    /// that a keystroke's write, the recogniser's timer and every reader of the session do not
    /// wait for it. The bytes are in the resident window until it is made, and
    /// [`Session::settle_spool_write`] takes the result of one that fails.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [Self::ingest_output], before changing either stream.
    pub fn ingest_output_deferring_the_spool(
        &mut self,
        bytes: &[u8],
        read: crate::history::ReadMark,
    ) -> Result<(Vec<AttachmentId>, Option<crate::history::SpoolWrite>)> {
        self.check_output(bytes.len())?;
        if bytes.is_empty() {
            return Ok((Vec::new(), None));
        }
        // A discard that met the write in flight is made here, before this batch is appended, where
        // no write is in flight: the appender is the only one that plans a write, and it waited for
        // its own. It is asked for only after a discard met a write, so a segment that cannot be
        // unlinked costs the maintenance pass a retry and not every batch.
        if self.history.discard_deferred() {
            self.discard_history_if_owed();
        }
        let (cursor, owed) = {
            let mut span = self.trace.acquisition(crate::trace::Site::IngestRetain);
            // What the index records with the time of this output: whether the clock that reads it
            // is one the host can prove.
            self.history
                .set_clock_proven(self.time.may_collect_expired());
            let appended = self.history.append_deferred(bytes, read)?;
            span.held();
            appended
        };
        let filtered = {
            let mut span = self.trace.acquisition(crate::trace::Site::IngestInterpret);
            // With the gate shut. A reply is let out under the input domain, with the gate read
            // there, so a keystroke that opens a paste while this batch is parsed cannot find
            // an answer already written into the middle of it.
            if self.history.private_at(cursor) && self.retains_content() && !self.grid_fenced {
                self.engine.set_history_kept(false);
                self.grid_fenced = true;
            }
            let filtered = self.engine.feed(cursor, bytes, InputDomain::shut_gate());
            // Noted with the batch, under the lock the retained output is read under, so a reader
            // of a page that reaches these bytes finds them named.
            self.history
                .note_withheld_strings(&filtered.withheld_strings);
            span.held();
            filtered
        };
        // The application is the only thing that decides whether bracketed paste is on, and the
        // canonical parser is the only thing that knows what it decided: a sequence split across
        // two reads, and one that appears inside a string and sets nothing, are both answered
        // correctly here and by nothing else. The recogniser is told after the batch is parsed,
        // which is the first moment the answer exists.
        self.set_bracketed_paste(self.engine.bracketed_paste());
        // The same batch may have changed what the console's key records are spelled as: DEC mode 1,
        // the keyboard protocol, or the backend's request for records. It is published beside the
        // paste mode, before the batch is delivered, so a write that follows output a person has
        // seen is spelled under the state that output set.
        self.input
            .lock()
            .set_console_input(self.engine.console_input());
        // The same batch may have changed the keyboard negotiation, and whoever holds the keys has
        // to be able to produce whatever it changed to.
        self.reevaluate_lease();
        let trace = self.trace.clone();
        let mut span = trace.acquisition(crate::trace::Site::IngestDeliver);
        let delivered = self.deliver(filtered);
        span.held();
        Ok((delivered, owed))
    }

    /// Settles a write to the spool that [`Session::ingest_output_deferring_the_spool`] owed and
    /// the disk did not take.
    pub fn settle_spool_write(&mut self) {
        self.history.settle_spool_write();
    }

    /// Takes the keys from a holder that can no longer supply what the application reads.
    ///
    /// Section 8 requires a mid-session mode change to re-evaluate each controller, and an
    /// incompatible lease to be released explicitly rather than left sending an encoding it only
    /// advertises. It runs in both directions and needs no separate arming for either: an
    /// application that turns an enhanced protocol on takes the keys from a terminal that cannot
    /// produce it, and one that turns it off leaves the ordinary encoding, which every declared
    /// terminal produces, so that terminal can acquire again.
    ///
    /// The release is the ordinary one. The epoch advances, the fence goes out, a paste this lease
    /// had open is closed before anything else reaches the application, and the bytes it handed over
    /// and the writer has not written go with it. The holder learns on its next write, which is
    /// `LEASE_LOST`: nothing is queued under a lease that has stopped existing.
    ///
    /// Returns whether the keys were taken.
    fn reevaluate_lease(&mut self) -> bool {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        let Some(holder) = input.holder() else {
            return false;
        };
        let required = self.engine.keyboard_negotiated();
        if self.attachments.supplies_encoding(holder, required) {
            return false;
        }
        let ending_epoch = input.epoch();
        let discarded_queue = input.release_attachment(holder);
        let framing = input.close_framing_for_takeover();
        let prefix = framing.discarded_prefix.len() as u64;
        let ended = self.end_lease(&mut input, discarded_queue.saturating_add(prefix));
        // What this lease lost is carried rather than dropped. Nobody asked for the release, so
        // there is no answer to put it in; the next acquire reports it with its own.
        input.carry_interrupted(
            discarded_queue,
            &ended,
            &framing,
            Self::delivered_paste_was_ours(&ended, ending_epoch),
        );
        let (carried, owed) = input.note_lease_change(0);
        input.carry_bytes(carried);
        drop(input);
        self.carry_out(owed, &mut FenceOutcome::default());
        self.pump_replies();
        true
    }

    /// Returns whether a paste the writer was holding open, or ended at a drop, belongs to the
    /// lease just ending.
    ///
    /// The writer keeps that latch because a terminator the framer accepted may have been queued
    /// behind a writer that never wrote it, and it clears the latch when it writes the correction.
    /// A correction made at a drop leaves a mark of its own, because the lease's end comes after it
    /// in one order and before it in the other, and has to say that a paste was closed in both.
    /// Two things follow. The value has to say *whose* paste it is, or a second lease change in the
    /// writer's window would report the same closure again; so it names the lease that wrote into
    /// the paste, as one more than that lease's epoch, and zero for no paste at all. And it has to
    /// be read before the fence goes out, or the writer's own answer to this change would be read
    /// as an answer about the lease before it; so the reading happens inside
    /// [`Session::end_lease`], on the boundary, and travels here.
    const fn delivered_paste_was_ours(ended: &LeaseEnded, ending_epoch: u64) -> bool {
        let ours = ending_epoch.saturating_add(1);
        ended.paste_open_for == ours || ended.paste_ended_for == ours
    }

    /// Returns what a lease the host ended by itself left behind and nobody has been told about.
    ///
    /// It is cleared by the next acquire, which reports it. A test reads it here because the wire
    /// answer belongs to that acquire rather than to the release.
    #[must_use]
    pub fn interrupted_input(&self) -> Interrupted {
        self.input.lock().interrupted_input()
    }

    /// Settles the screen when the terminal's output goes quiet.
    ///
    /// The engine holds the last scalar of a run back in case a combining mark follows it, so a
    /// screen that has stopped changing is only final once this has run. The read loop calls it
    /// when a read finds nothing waiting.
    pub fn quiesce_output(&mut self) -> Vec<AttachmentId> {
        let filtered = self.engine.quiesce(InputDomain::shut_gate());
        self.reconsider_incomplete_restorations();
        self.deliver(filtered)
    }

    /// Asks again of every terminal kept on a projection by the screen it was given whether a
    /// screen drawn now would carry everything.
    ///
    /// A restoration that left something out keeps its terminal on a projection, and nothing about
    /// the terminal changes afterwards: what changes is the session's screen. The wrapped line
    /// scrolls off or is cleared, the wrap is no longer pending, the title stack is popped. The
    /// answer is read from the screen as the engine holds it, which is the settled one when the
    /// session's output has just gone quiet, and an attachment it now favours is served the stream
    /// again through the change `deliver` makes for every attachment that moves between the two,
    /// which draws it a screen of its own at a boundary. Nothing is drawn for anybody here, so
    /// nothing is counted among what renderings left out.
    ///
    /// The question is asked once per output cursor and projection generation, and terminals that
    /// would be drawn the same restoration share one answer. A quiet moment at the cursor last
    /// asked about follows a read that ended inside a sequence, or the end of the stream, and no
    /// terminal can begin forwarding there. A change of the session's size moves the generation
    /// without moving the cursor, and reflows the screen, so it asks again; it can come between a
    /// read and the next quiet moment, when the last scalar of a run is still held back and is not
    /// on the screen that is asked, and that quiet moment moves the cursor and asks once more. A
    /// terminal's own window report asks the question where it is made, when the window is new
    /// and when the session has told the terminal to begin again.
    fn reconsider_incomplete_restorations(&mut self) {
        let asked = (
            self.engine.output_cursor(),
            self.engine.projection_generation(),
        );
        if std::mem::replace(&mut self.reconsidered_at, asked) == asked {
            return;
        }
        self.attachments
            .set_carryable(self.engine.direct_is_carryable());
        let mut answers = Vec::new();
        for attachment_id in self.attachments.held_by_restoration() {
            let Ok(dimensions) = self.attachment_dimensions(attachment_id) else {
                continue;
            };
            let keyboard = self.attachments.keyboard_control(attachment_id);
            let scope = self.content_scope(attachment_id);
            if !scope.shows_the_other_buffer() {
                // The other buffer's rows are always left out of what a caller that is not drawn
                // the whole screen is drawn, so such a terminal never has a screen to be handed
                // the stream from.
                continue;
            }
            let key = (dimensions, keyboard, scope);
            let continues = match answers.iter().find(|(asked, _)| *asked == key) {
                Some((_, continues)) => *continues,
                None => {
                    let carried = self
                        .engine
                        .carried_by_restoration(dimensions, keyboard, scope);
                    answers.push((key, carried.continues_the_stream()));
                    carried.continues_the_stream()
                }
            };
            self.attachments.note_restoration(attachment_id, continues);
        }
    }

    /// Writes anything the host owes the application that the gate now allows.
    ///
    /// The lane is drained when output arrives, which is the common case: an application that asked
    /// a question is usually about to write something. It is not the only case. A reply held back
    /// because a bracketed paste was open has nothing to wait for once the paste closes, and an
    /// application that asked and then sat still would wait for ever. Every place that opens the
    /// gate calls this.
    pub fn pump_replies(&mut self) {
        // The lane is drained and its answers queued in one hold of the input domain, with the
        // gate read in that hold: a keystroke that opens a bracketed paste cannot come between the
        // gate being read and the answers being queued behind it.
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        // Said before the room is read, not after: room the writer gives back while this pass
        // runs wakes the pump only if answers are already known to wait, and a pass that reads
        // no room and then says so would miss room that came back in between.
        if self.engine.replies_pending() {
            input.publish_waiting_replies();
        }
        let replies = self
            .engine
            .drain_replies(input.lane_gate(), input.reply_allowance());
        #[cfg(feature = "testing")]
        input.writer().pump_hold.stand();
        let applied = input.queue_replies(replies);
        // One drain takes a bounded part of the lane, and no more than the queue for the terminal
        // has room for: an answer past that stays in the lane. What is left, and the gate lets out,
        // is looked at again whenever a keystroke next passes and whenever the writer gives room
        // back: neither can take this session, so the pump is told here that something waits. What
        // a closed gate holds back is let out by the keystroke that opens the gate.
        let waiting = self.engine.replies_pending() && input.lane_gate().allows_write();
        input.set_replies_waiting(waiting);
        // An answer that waits is also dropped at its deadline when no room comes back and nothing
        // else happens, and a closed gate does not stop it from ageing, so the pump is told when
        // the first deadline of what the drain left is, whatever the gate allows, and looks again
        // when the lane's clock has passed it.
        let expiry = self.engine.next_reply_expiry_ms();
        let expiry_changed = input.set_reply_expiry(expiry);
        drop(input);
        if expiry_changed {
            shared.wake_pump();
        }
        // The machine's answer to them can let more out, and is looked at again, which must find
        // this batch already queued.
        if let Some(Applied { mut outcome, owed }) = applied {
            self.carry_out(owed, &mut outcome);
            self.pump_replies();
        }
    }

    /// Returns how many answers did not reach the application after they left the response lane:
    /// each was past its lane deadline before the writer had written any of it, or the writer had
    /// ended, or was ending, and left it unwritten. An answer dropped inside the lane, past its
    /// deadline, is in the lane's record and not here.
    #[must_use]
    pub fn replies_dropped(&self) -> u64 {
        self.input.lock().replies_dropped()
    }

    /// Sends one projected attachment what it is owed: a bounded update, or a fresh screen.
    ///
    /// The update is bounded because that is what section 8 requires of ordinary output: a
    /// projected attachment is not redrawn after every batch. A client that holds a screen this
    /// engine can still continue from is sent the rows that changed; one that holds nothing, or
    /// whose base has fallen outside the replay window, or whose change is larger than one bounded
    /// update, is installed again from a snapshot.
    ///
    /// Returns whether the subscriber was told to resynchronise.
    fn publish_projection(
        &mut self,
        attachment_id: AttachmentId,
        dimensions: Dimensions,
        reset: Option<ProjectionResetReason>,
        oldest: u64,
    ) -> bool {
        let held = self.projections.held(attachment_id);
        let owed = match held {
            Some(held) if reset.is_none() => self
                .engine
                .projection_advance(
                    held,
                    self.window_of(attachment_id, dimensions),
                    self.content_scope(attachment_id),
                )
                .unwrap_or(crate::snapshot::Owed::Snapshot(
                    ProjectionResetReason::ReplayGap,
                )),
            // The engine said what replaced the screen, so the client is told that rather than
            // being left to infer it. An attachment holding nothing is being installed for the
            // first time.
            _ => crate::snapshot::Owed::Snapshot(reset.unwrap_or(ProjectionResetReason::Attached)),
        };
        let update = match owed {
            crate::snapshot::Owed::Nothing => return false,
            crate::snapshot::Owed::Update(update) => update,
            crate::snapshot::Owed::Snapshot(reason) => {
                // The subscriber's own send queue is what a screen has to fit: this is the one
                // message a client cannot use part of, so a screen too large for that queue is cut
                // to it and marked degraded rather than refused for ever.
                let budget = self.hub.limit_of(attachment_id);
                // And how much of the screen this client's authority reaches: a caller drawn the
                // live screen alone is paged the buffer that is showing and never the other one.
                let scope = self.content_scope(attachment_id);
                let window = self.window_of(attachment_id, dimensions);
                match self.engine.projection_install(
                    window,
                    reason,
                    InputDomain::shut_gate(),
                    budget,
                    scope,
                ) {
                    Ok((update, _settled)) => {
                        // Taking a snapshot settles the screen. It changes no display state here,
                        // because the screen was settled before this loop began, but it can still
                        // release replies the response lane held in the moment between, and those
                        // are the application's.
                        self.pump_replies();
                        update
                    }
                    Err(_) => {
                        // The engine's state cannot be spelled on the wire, which this engine
                        // cannot produce. The client is told to install a fresh screen rather than
                        // being left holding one that no longer matches.
                        self.projections.forget(attachment_id);
                        self.hub.require_resync(
                            attachment_id,
                            ResyncReason::ProjectionReset,
                            self.history.next_cursor(),
                            oldest,
                        );
                        return true;
                    }
                }
            }
        };
        let held = crate::snapshot::Held {
            base: update.base,
            viewport: self
                .engine
                .anchored_viewport(self.window_of(attachment_id, dimensions)),
            screen_top_row: self.engine.live_top_row(),
        };
        for outgoing in update.events {
            let cursor = outgoing.event.cursor();
            if self.hub.publish_projection(
                attachment_id,
                cursor,
                outgoing.event,
                outgoing.bytes,
                oldest,
            ) {
                // Its queue filled part way through. What it has is not a screen, so the base goes
                // with it and the fresh snapshot it asks for starts again.
                self.projections.forget(attachment_id);
                return true;
            }
        }
        self.projections.record(attachment_id, held);
        false
    }

    /// Records side effects as durable host events, in one transaction and in the order they began.
    ///
    /// What is kept is what each effect asked for and where in the stream it happened. A journal
    /// that cannot take them has faulted, and says so to everything that reads the journal's
    /// condition.
    fn record_host_events(&mut self, unrecorded: &mut Unrecorded) {
        let mut kept: Vec<(&SideEffect, Kept)> = unrecorded
            .undelivered
            .iter()
            .map(|effect| (effect.as_ref(), Kept::Undelivered))
            .chain(
                unrecorded
                    .declined
                    .iter()
                    .map(|effect| (effect.as_ref(), Kept::Declined)),
            )
            .collect();
        // A notification may have begun in a private read and finished after release,
        // or waited in an attachment's queue. The journal would store its text.
        kept.retain(|(effect, _)| {
            !self.history.private_at(effect.at)
                || !matches!(
                    effect.kind,
                    kr_term::sideeffect::SideEffectKind::Notification { .. }
                )
        });
        // The order they began in, whichever way each was kept.
        kept.sort_by_key(|(effect, _)| effect.at);
        if let Some(journal) = self.journal.as_mut() {
            let _ = journal.record_kept_host_events(kept, kr_ipc::now_ms());
        }
    }

    /// Records the side effects a delivery was owed and could not write, as durable host events.
    ///
    /// A subscription that another replaces writes the effects queued on it first. The ones it
    /// cannot write are what this takes: a write that failed stops it, and so does a client that was
    /// never sent the beginning of its stream, because only a gap notice reached it or its
    /// restoration stopped part way. Each is a host event rather than something lost.
    pub fn record_abandoned_effects(&mut self, effects: &mut [Arc<SideEffect>]) {
        self.record_host_events(&mut Unrecorded {
            undelivered: effects.to_vec(),
            declined: Vec::new(),
        });
    }

    /// Delivers one side effect to the attachment it was routed to, or leaves it to be recorded.
    ///
    /// The destination is the attachment that held the input lease, at the epoch it held it, when
    /// the application caused the effect, and it is the destination only while it still does: the
    /// lease can end between the engine routing an effect and this delivering it, and an effect is
    /// never handed to whoever holds the lease next. An effect with no destination left, or one the
    /// destination's stream has no room for or is not taking, is added to `unrecorded`, so nothing
    /// the application asked for leaves the session unrecorded. A queue with no room also tells the
    /// attachment to begin again, and it is one of the attachments this returns.
    fn deliver_effect(
        &mut self,
        owed: &OwedEffect,
        oldest: u64,
        resynchronised: &mut Vec<AttachmentId>,
        unrecorded: &mut Unrecorded,
    ) {
        let SideEffectDestination::Attachment { id, epoch } = owed.effect.destination else {
            unrecorded.undelivered.push(Arc::clone(&owed.effect));
            return;
        };
        let holds_the_keys = {
            let input = self.input.lock();
            input.holder() == Some(id) && input.epoch() == epoch.get()
        };
        if !holds_the_keys {
            unrecorded.undelivered.push(Arc::clone(&owed.effect));
            return;
        }
        // The holder's terminal may take no clipboard writes: an attachment that arrived over a
        // process bridge from an environment whose owner named no clipboard destination says so.
        // The write is sent to nobody, which is what makes a destination the owner chose the only
        // one a clipboard write reaches, and is a host event of its own kind so that what was
        // asked, and when, is not lost.
        if matches!(owed.effect.kind, SideEffectKind::ClipboardWrite { .. })
            && self
                .attachments
                .get(id)
                .is_some_and(|attachment| !attachment.clipboard_writes)
        {
            unrecorded.declined.push(Arc::clone(&owed.effect));
            return;
        }
        match self.hub.publish_effect(id, owed, oldest) {
            EffectOutcome::Queued => {}
            EffectOutcome::Overflowed => {
                resynchronised.push(id);
                unrecorded.undelivered.push(Arc::clone(&owed.effect));
            }
            EffectOutcome::Refused => unrecorded.undelivered.push(Arc::clone(&owed.effect)),
        }
    }

    /// Tells one attachment to begin again, after it has been sent what this batch owes it.
    ///
    /// A stream that has been told to resynchronise is sent nothing more, so an effect this batch
    /// completed for the attachment is delivered first, while its stream still takes them: the
    /// byte that ends a sequence can also be the byte that makes the attachment begin again, and
    /// the screen it installs next carries no effect. The spans of this batch are not owed to it,
    /// because what it installs covers them, so only effects are taken out of `effects` here.
    fn begin_again(
        &mut self,
        attachment_id: AttachmentId,
        next: u64,
        oldest: u64,
        effects: &mut Vec<OwedEffect>,
        resynchronised: &mut Vec<AttachmentId>,
        unrecorded: &mut Unrecorded,
    ) {
        let (owed, rest): (Vec<_>, Vec<_>) =
            std::mem::take(effects).into_iter().partition(|owed| {
                matches!(
                    owed.effect.destination,
                    SideEffectDestination::Attachment { id, .. } if id == attachment_id
                )
            });
        *effects = rest;
        for owed in &owed {
            self.deliver_effect(owed, oldest, resynchronised, unrecorded);
        }
        self.hub
            .require_resync(attachment_id, ResyncReason::ProjectionReset, next, oldest);
        resynchronised.push(attachment_id);
    }

    /// Delivers one interpreted batch to the attachments and the application.
    ///
    /// The order this runs in is the contract:
    ///
    /// 1. **What the host owes the application** goes into its terminal input. It asked and it is
    ///    waiting, and nothing a person is typing comes before an answer that only the host has.
    /// 2. **The presentation of every subscriber is settled**, and one that has just moved between
    ///    the two is told to install a fresh screen. A terminal that is about to be drawn a
    ///    rendering must not first receive the bytes that assume it is the session's size.
    /// 3. **The stream is published in source order.** A bell that happened between two spans is
    ///    delivered between them, so the attachment holding the input lease never sees a cursor go
    ///    backwards and never hears a bell in the wrong place.
    /// 4. **Every terminal of another size is drawn the screen it can see**, once per attachment,
    ///    because each is looking at its own window.
    fn deliver(&mut self, mut filtered: crate::projection::Filtered) -> Vec<AttachmentId> {
        // The engine's answer is recorded first, so a summary and a delivery cannot disagree about
        // how an attachment is being served. Which of them may *begin* forwarding is settled with
        // it, because that answer depends on where the parser stands and not only on a size.
        if filtered.projection_reset {
            // The screen was replaced rather than changed, and what replaced it has no history
            // above it: the alternate buffer keeps none, and a full reset starts the rows again.
            // Every window therefore comes back to the live screen with it, before anything reads
            // where a window is: whether an attachment may take the stream depends on that answer,
            // and a window nobody is above is not a reason to keep drawing a projection.
            self.attachments.clear_history_windows();
        }
        self.attachments
            .set_carryable(self.engine.direct_is_carryable());
        self.settle_forwarding(None);
        let projected = self.attachments.projected();
        if !projected.is_empty() {
            // Taking a snapshot settles the screen, which releases whatever the engine was holding
            // back. Settling once here, before any snapshot, is what stops those bytes disappearing
            // inside the first projected subscriber's repaint when a direct attachment was owed
            // them.
            let settled = self.engine.quiesce(InputDomain::shut_gate());
            filtered.absorb(settled);
        }
        // The lane is drained after the batch is parsed, with the gate as it stands then. A
        // projected attachment's settling is a second look at the lane, as it was when the
        // engine drained the lane inside each of the two calls.
        self.pump_replies();
        if !projected.is_empty() {
            self.pump_replies();
        }
        // Nothing holds the input lease for these, so there is no terminal they belong to. Section 8
        // makes each a durable host event rather than something shown to whoever is watching, and so
        // is every effect below that has nowhere to go: they are all kept at the end of the call,
        // in one transaction.
        let mut unrecorded = Unrecorded {
            undelivered: filtered.host_events.into_iter().map(Arc::new).collect(),
            declined: Vec::new(),
        };
        let oldest = self.history.oldest_retained_cursor();
        let next = self.history.next_cursor();
        let mut resynchronised = Vec::new();
        let mut effects = std::mem::take(&mut filtered.effects);

        let projecting: std::collections::BTreeSet<AttachmentId> =
            projected.iter().map(|(id, _)| *id).collect();
        for attachment_id in self.hub.subscribers() {
            let presentation = if projecting.contains(&attachment_id) {
                crate::output::Presentation::Projected
            } else {
                crate::output::Presentation::Direct
            };
            if self.hub.set_presentation(attachment_id, presentation) {
                // What it holds is not what it is about to be served, so the base goes with the
                // change: an attachment that has become direct is handed bytes, and one that has
                // become projected is installed from a snapshot rather than continued from a
                // screen it was drawn in another form.
                self.projections.forget(attachment_id);
                self.begin_again(
                    attachment_id,
                    next,
                    oldest,
                    &mut effects,
                    &mut resynchronised,
                    &mut unrecorded,
                );
            }
        }
        // A projection reset, or a span the engine cleared that this host could no longer produce,
        // means no client's screen continues from the one it holds. Both are answered the same
        // way: install a fresh screen rather than drawing on top of one with a hole in it.
        //
        // A projected attachment is installed again *in band*, in this same call: the projection
        // protocol has a reset of its own, and a client that has been sent one followed by a fresh
        // snapshot needs no round trip to ask for what it has already been given. Forgetting its
        // base is what makes the loop below install rather than continue. A direct attachment has
        // no such event, so it is told to resynchronise and asks for a new screen itself.
        let reset_reason = if filtered.projection_reset {
            Some(ProjectionResetReason::BufferSwitch)
        } else if filtered.lost {
            Some(ProjectionResetReason::ReplayGap)
        } else {
            None
        };
        if reset_reason.is_some() {
            for attachment_id in self.hub.subscribers() {
                if projecting.contains(&attachment_id) {
                    self.projections.forget(attachment_id);
                    continue;
                }
                self.begin_again(
                    attachment_id,
                    next,
                    oldest,
                    &mut effects,
                    &mut resynchronised,
                    &mut unrecorded,
                );
            }
        }

        // One ordered stream. The spans a terminal may take and the side effects that belong to
        // the lease holder are two views of the same output, and the holder receives both, so they
        // are published in the order the application produced them.
        let mut pieces: Vec<Piece> = Vec::with_capacity(filtered.direct.len() + effects.len());
        pieces.extend(filtered.direct.into_iter().map(Piece::Span));
        pieces.extend(effects.into_iter().map(Piece::Effect));
        pieces.sort_by_key(Piece::order);
        for piece in pieces {
            match piece {
                Piece::Effect(owed) => {
                    self.deliver_effect(&owed, oldest, &mut resynchronised, &mut unrecorded);
                }
                Piece::Span(span) => {
                    // What each subscriber is sent of the span is decided by how much of the
                    // screen its caller's authority reaches, read where that is recorded.
                    let scopes = &self.content_scopes;
                    let bytes = Arc::new(span.bytes);
                    // The components that observe the terminal are offered the span as the owner's
                    // own terminal receives it. This is a push onto a bounded lane: it takes a leaf
                    // lock for a moment and makes no call, so nothing here waits for a component.
                    if let Some(lane) = self.observation.as_ref() {
                        let _pushed = lane.push_terminal_read(
                            &bytes,
                            kr_ipc::now_ms().get(),
                            self.history.private_at(span.cursor),
                        );
                    }
                    resynchronised.extend(self.hub.publish_direct(
                        span.cursor,
                        &bytes,
                        &span.behind_the_screen,
                        oldest,
                        |attachment_id| scopes.get(&attachment_id).copied().unwrap_or_default(),
                    ));
                }
            }
        }

        self.record_host_events(&mut unrecorded);
        if self.grid_fenced && !self.history.private_at(self.engine.output_cursor()) {
            self.engine.set_history_kept(true);
            self.grid_fenced = false;
        }

        for (attachment_id, dimensions) in projected {
            if self.hub.is_resynchronising(attachment_id) {
                // It has been told to install a fresh screen and is not being sent updates in the
                // meantime. Building one for it would spend the work and then throw it away.
                continue;
            }
            if self.publish_projection(attachment_id, dimensions, reset_reason, oldest) {
                resynchronised.push(attachment_id);
            }
        }
        resynchronised.sort_unstable();
        resynchronised.dedup();
        resynchronised
    }

    /// Builds a snapshot of present state at the current cursor.
    ///
    /// The agent resources are passed in rather than read here: they belong to the host's broker,
    /// which is a separate lock, and the caller takes the page it wants under both.
    #[must_use]
    pub fn snapshot(
        &self,
        agent_resources: kr_protocol::projection::AgentResourceSnapshot,
    ) -> EventsSnapshotResult {
        EventsSnapshotResult {
            cursor: U64::new(self.history.next_cursor()),
            session: self.summary_without_application(),
            geometry: self.attachments.geometry(),
            lease: self.lease(),
            attachments: self.attachments(),
            oldest_retained_cursor: U64::new(self.history.oldest_retained_cursor()),
            taken_at_ms: kr_ipc::now_ms(),
            agent_resources,
            agent_instances: self.agent_instances(),
        }
    }

    /// Announces what one agent instance is now to every attached view, and keeps it.
    ///
    /// The announcement is counted, kept and published under this session's lock, so a list read
    /// under the same lock either includes it or comes before it, and [`Self::agent_instances`]
    /// carries the sequence of the last announcement it includes. An instance that ended leaves the
    /// list. Each view is charged the event against its queue bound, like an agent resource.
    pub fn announce_instance(&mut self, instance: kr_protocol::projection::AgentInstanceSummary) {
        self.agent_instances.sequence = self.agent_instances.sequence.saturating_add(1);
        if instance.ended_at.is_present() {
            self.agent_instances
                .live
                .remove(&instance.application_instance_id);
        } else {
            self.agent_instances
                .live
                .insert(instance.application_instance_id, instance.clone());
        }
        let event = kr_protocol::projection::AgentInstanceEvent {
            session_id: self.config.session_id,
            sequence: U64::new(self.agent_instances.sequence),
            instance,
        };
        let cost = crate::snapshot::wire::measure(&event).map_or(256, |cost| cost.bytes);
        let oldest = self.history.oldest_retained_cursor();
        let cursor = self.history.next_cursor();
        for attachment_id in self.hub.subscribers() {
            if self
                .hub
                .publish_agent_instance(attachment_id, cursor, event.clone(), cost, oldest)
            {
                self.projections.forget(attachment_id);
            }
        }
    }

    /// Returns the session's live agent instances, with the sequence of the last announcement the
    /// list includes.
    #[must_use]
    pub fn agent_instances(&self) -> kr_protocol::projection::AgentInstanceList {
        kr_protocol::projection::AgentInstanceList {
            sequence: U64::new(self.agent_instances.sequence),
            instances: self.agent_instances.live.values().cloned().collect(),
        }
    }

    /// Returns what tells the supervision and the adoption watch that a process can have started
    /// in this session.
    #[must_use]
    pub fn activity(&self) -> Arc<crate::lifecycle::Activity> {
        Arc::clone(&self.activity)
    }

    /// Returns the clock the response lane's deadlines are measured on, which the pump reads to
    /// know when an answer's deadline has passed.
    #[must_use]
    pub(crate) fn lane_clock(&self) -> Arc<dyn kr_ipc::clock::SharedClock> {
        self.engine.clock()
    }

    /// Returns how long the supervision lets this session go between observations while nothing
    /// is happening in it.
    #[must_use]
    pub const fn idle_sweep(&self) -> std::time::Duration {
        self.idle_sweep
    }

    /// Sets how long the supervision lets this session go between observations while nothing is
    /// happening in it, before the session is run, for the host's own tests: a case about how an
    /// exit is noticed puts the sweep out of reach. The default is
    /// [`crate::lifecycle::IDLE_SWEEP_INTERVAL`]. It compiles to nothing without the `testing`
    /// feature, and no shipped build enables it.
    #[cfg(feature = "testing")]
    pub const fn set_idle_sweep(&mut self, interval: std::time::Duration) {
        self.idle_sweep = interval;
    }

    /// Holds the session in the next close, after the close has been admitted and before the
    /// calls that follow the admission, until the second end returned is used or dropped, for
    /// this host's own tests. The first end says that the close has arrived there. The wait
    /// blocks its thread, as a call that waits for a disk does.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_close_tail_blocking(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.close_tail_stall.arm_blocking()
    }

    /// Returns the process group the terminal has in the foreground, for the adoption watch: all a
    /// look reads while the root shell has the terminal.
    ///
    /// None where [`Session::foreground`] is none: once the session no longer accepts input, before
    /// its shell runs, and where the platform reports no foreground group.
    #[cfg(unix)]
    #[must_use]
    pub fn foreground_group(&self) -> Option<i32> {
        #[cfg(feature = "testing")]
        self.note_foreground_read();
        if !self.state().accepts_input() || self.shell.is_none() {
            return None;
        }
        self.pty.foreground_group()
    }

    /// Returns the process group the terminal has in the foreground. A platform with no foreground
    /// group reports none, so what needs the group, a paste of a path, is not available there.
    #[cfg(not(unix))]
    #[must_use]
    pub fn foreground_group(&self) -> Option<i32> {
        None
    }

    /// Returns what the terminal has in the foreground, for the adoption watch: its process group,
    /// the root shell, and what the latest prompt generation's resolves were answered with.
    ///
    /// None once the session no longer accepts input, before its shell runs, and where the
    /// platform reports no foreground group.
    #[cfg(unix)]
    #[must_use]
    pub fn foreground(&self) -> Option<crate::broker::adoption::Foreground> {
        #[cfg(feature = "testing")]
        self.note_foreground_read();
        if !self.state().accepts_input() {
            return None;
        }
        let root_shell = self.root_identity()?;
        // The line running now is the one whose block started last; answers another line was
        // given describe another invocation.
        let line = self.command_records.line();
        Some(crate::broker::adoption::Foreground {
            group: self.pty.foreground_group()?,
            root_shell,
            answered: self.answered.for_line(line),
            generation: self.name_generation(),
            // The mark is the line's own: a program started under privacy mode is still named by
            // its image when it holds the terminal after privacy mode is off.
            private: !self.retains_content() || self.command_records.line_left_out(),
        })
    }

    /// Returns when the terminal's foreground has been read, oldest first, for this host's own
    /// tests: what a test counts, over a window of its own, to know whether a session nothing is
    /// happening in is being looked at.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn foreground_reads(&self) -> Vec<std::time::Instant> {
        self.foreground_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Records a read of the terminal's foreground, for this host's own tests.
    #[cfg(all(unix, feature = "testing"))]
    fn note_foreground_read(&self) {
        self.foreground_reads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(std::time::Instant::now());
    }

    /// Returns the oldest output cursor this session can still replay.
    #[must_use]
    pub fn oldest_retained_cursor(&self) -> u64 {
        self.history.oldest_retained_cursor()
    }

    /// Reads one page of retained output.
    ///
    /// # Errors
    ///
    /// Returns an error when the spool cannot be read.
    pub fn history_page(&self, from_cursor: u64, max_bytes: u64) -> Result<HistoryPageResult> {
        self.history.page(from_cursor, max_bytes)
    }

    /// Reads one page of retained output for a reader that reaches `reach` of it, and is given
    /// what a terminal takes for a file or a picture, and the text of a clipboard write or a
    /// notification, only when `files` says so.
    ///
    /// # Errors
    ///
    /// Returns an error when the spool cannot be read.
    pub fn history_page_within(
        &self,
        from_cursor: u64,
        max_bytes: u64,
        reach: crate::history::Reach,
        files: crate::history::Files,
    ) -> Result<HistoryPageResult> {
        match files {
            crate::history::Files::Served => {
                self.history.page_within(from_cursor, max_bytes, reach)
            }
            crate::history::Files::Withheld => self.history.page_without_files(
                from_cursor,
                max_bytes,
                reach,
                self.engine.settled_cursor(),
            ),
        }
    }

    /// Returns why a cursor is no longer retained, when this host recorded a reason.
    ///
    /// The gap a page carries says what is gone; this says which of section 20's bounds took it,
    /// so a caller that is told to resynchronise can say why rather than only that.
    #[must_use]
    pub fn history_gap_cause(&self, cursor: u64) -> Option<kr_protocol::recovery::HistoryGapCause> {
        self.history
            .page(cursor, 1)
            .ok()
            .and_then(|page| page.gap.as_ref().and_then(|gap| gap.cause))
    }

    /// Returns how many bytes of output this session retains.
    #[must_use]
    pub fn retained_output_bytes(&self) -> u64 {
        self.history.retained_bytes()
    }

    /// Applies section 20's retention to this session's retained output.
    ///
    /// `host_bytes` is what every session on this host retains. The host cap is a ceiling on the
    /// whole host rather than a sum of per-session allowances, so a session inside its own cap
    /// still gives bytes up when the host is over its.
    /// `age_permitted` is the host time contract's answer to whether expiry-based collection may
    /// run. A clock this host cannot prove stops the seven-day bound and leaves the caps, which
    /// depend on no clock at all.
    pub fn apply_output_retention(
        &mut self,
        retention: crate::persistence::retention::OutputRetention,
        host_bytes: u64,
        now_ms: kr_protocol::scalars::TimestampMs,
        age_permitted: bool,
    ) -> Vec<crate::persistence::retention::Eviction> {
        self.history
            .apply_retention(retention, host_bytes, now_ms, age_permitted)
    }

    /// Tells one attachment to install a fresh snapshot.
    pub fn require_resync(&mut self, attachment_id: AttachmentId, reason: ResyncReason) {
        self.hub.require_resync(
            attachment_id,
            reason,
            self.history.next_cursor(),
            self.history.oldest_retained_cursor(),
        );
    }

    /// Returns the capabilities one attachment was granted.
    #[must_use]
    pub fn attachment_capabilities(
        &self,
        attachment_id: AttachmentId,
    ) -> Option<CanonicalSet<AttachmentCapability>> {
        self.input.lock().capabilities(attachment_id).cloned()
    }

    /// Returns every attachment, for diagnostics and snapshots.
    #[must_use]
    pub fn attachments(&self) -> Vec<AttachmentSummary> {
        let input = self.input.lock();
        self.attachments.summaries(|id| {
            input
                .capabilities(id)
                .cloned()
                // An attachment that is leaving has lost its capabilities before the table lets it
                // go, and its summary shows none.
                .unwrap_or_else(CanonicalSet::new)
        })
    }

    /// Refuses an operation that needs a session which is still running.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::SessionClosed`] once the session is closed. A session that has begun
    /// closing is still running and is not refused here.
    pub fn require_live(&self) -> Result<()> {
        self.require_running()
    }

    /// Decides whether this session can admit the attachment these parameters ask for.
    ///
    /// The admission path calls this before anything durable is written, and [`Self::attach`]
    /// applies the same rules where the attachment is made. Section 9 requires a refusal the host
    /// can decide to be a rejection, and a rule applied only inside the effect cannot be one.
    ///
    /// # Errors
    ///
    /// Returns the first reason the attachment cannot be admitted, including a session that is no
    /// longer running.
    pub fn attachable(&self, params: &SessionAttachParams) -> Result<()> {
        self.attachments.admissible(params).map(|_| ())
    }

    /// Decides whether one attachment may be given the geometry.
    ///
    /// # Errors
    ///
    /// Returns the first reason the transfer cannot be admitted.
    pub fn transferable(&self, attachment_id: AttachmentId) -> Result<()> {
        self.attachments.transferable(attachment_id)
    }

    /// Decides whether one attachment may resize the session now.
    ///
    /// The dimensions, the ownership and the epoch, which is every reason a resize can be refused
    /// from what this host already holds. [`Self::resize`] applies the same three where the size
    /// changes.
    ///
    /// # Errors
    ///
    /// Returns the first reason the resize cannot be admitted.
    pub fn resizable(
        &self,
        attachment_id: AttachmentId,
        dimensions: Dimensions,
        expected_epoch: u64,
    ) -> Result<()> {
        self.attachments
            .check_resize(attachment_id, dimensions, expected_epoch)
    }

    /// Decides whether one attachment may take or drop a geometry claim.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InvalidArgument`] when a semantic attachment claims geometry or the
    /// attachment does not hold the geometry right, and [`WorkerError::UnknownAttachment`] when
    /// the identifier names no attachment of this session.
    pub fn configurable(&self, attachment_id: AttachmentId, claim_geometry: bool) -> Result<()> {
        self.attachments
            .check_configure(attachment_id, claim_geometry)
    }

    /// Decides whether one attachment may report a viewport of these dimensions.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InvalidArgument`] when the dimensions are not ones this host serves
    /// or the attachment has no terminal presentation, and [`WorkerError::UnknownAttachment`] when
    /// the identifier names no attachment of this session.
    pub fn viewportable(
        &self,
        attachment_id: AttachmentId,
        dimensions: Dimensions,
        position: Option<kr_protocol::attachment::ViewportPosition>,
    ) -> Result<()> {
        self.attachments.check_viewport(attachment_id, dimensions)?;
        self.window_refusal(attachment_id, dimensions, position)
    }

    /// Why this attachment may not put its window where the report asks, when it may not.
    ///
    /// Both answers are about the request rather than about anything the report would change, so
    /// they belong where a refusal is still a refusal: before the marker that says the effect may
    /// have happened. A refusal raised after it would be an outcome nobody can read, and the
    /// requests behind it would wait on a receipt that never resolves.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::PresentationUnsupported`] when a caller shown the live screen and no
    /// retained content beyond it asks for a window above it, and [`WorkerError::InvalidArgument`]
    /// when the smallest screen of that window will not cross the queue this attachment holds.
    fn window_refusal(
        &self,
        attachment_id: AttachmentId,
        dimensions: Dimensions,
        position: Option<kr_protocol::attachment::ViewportPosition>,
    ) -> Result<()> {
        // What this attachment's caller may be shown decides whether it may look above the live
        // page at all. A caller narrowed to the live screen is served the screen that is showing
        // and no retained content beyond it, and a window in the session's history is exactly that
        // content: it is refused rather than quietly answered with the live screen, because a
        // client told its window moved would draw as though it had. A line of the live screen is
        // the live screen's own, so it may name one.
        if matches!(
            position,
            Some(
                kr_protocol::attachment::ViewportPosition::Row(_)
                    | kr_protocol::attachment::ViewportPosition::Above(_)
            )
        ) && !self.content_scope(attachment_id).shows_the_rows_above()
        {
            return Err(WorkerError::PresentationUnsupported {
                detail: "this attachment is shown the live screen and no retained rows above it, \
                         so its window cannot be placed in the session's history"
                    .to_owned(),
            });
        }
        // The dimensions this report carries are checked before anything is built for them: a
        // report that violates a constraint is refused for that, and naming a limit is the answer
        // section 8 asks for rather than a figure about a queue.
        if let Some(violation) = dimensions.violations().into_iter().next() {
            return Err(WorkerError::Dimensions(violation));
        }
        // And the screen that window needs has to cross the queue this attachment already has. A
        // window above the live page carries the rows it shows and the live screen behind them, so
        // it can be a larger screen than the one this subscriber was admitted for; being told the
        // window moved and then that the queue is full is two answers where there should be one.
        // The size is part of the question: the same row in a taller window is a larger screen.
        let anchor = self.engine.resolve_position(position, dimensions);
        let before_top_row = self.attachments.history_top_row(attachment_id);
        let before_dimensions = self.attachments.own_dimensions(attachment_id).flatten();
        if anchor.is_history()
            && (anchor.history_row() != before_top_row || before_dimensions != Some(dimensions))
        {
            let limit = self.hub.limit_of(attachment_id);
            let minimum = self.engine.minimum_projection_install(
                crate::projection::Window {
                    anchor,
                    ..crate::projection::Window::live(dimensions)
                },
                self.content_scope(attachment_id),
            )?;
            if limit > 0 && limit < minimum {
                return Err(WorkerError::InvalidArgument(format!(
                    "a send queue of {limit} bytes cannot carry this window: it is admitted \
                     against {minimum} bytes, which is what the smallest screen of it costs with \
                     the longest reason a reset can carry, and a client holding part of a screen \
                     holds none of it"
                )));
            }
        }
        Ok(())
    }

    /// Decides whether one attachment can supply the input encoding this application reads.
    ///
    /// Section 8: the lease goes to a controller that can supply the encoding the application
    /// reads. Refusing leaves the attachment everything else it has - it goes on watching, and its
    /// typed actions are unaffected - rather than letting it send an encoding that means other
    /// keys. It is refused whichever way the mismatch runs: a terminal nobody was allowed to ask
    /// about is as likely to be in an enhanced protocol somebody else left it in as it is to be in
    /// the ordinary one, and neither this host nor that terminal can say which.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InputIncompatible`] when the attachment cannot supply the encoding,
    /// and [`WorkerError::UnknownAttachment`] when it names no attachment of this session.
    pub fn input_compatible(&self, attachment_id: AttachmentId) -> Result<()> {
        let required = self.engine.keyboard_negotiated();
        match self.attachments.encoders(attachment_id) {
            Some(Some(encoders)) if encoders.supplies(required) => Ok(()),
            Some(offered) => Err(WorkerError::InputIncompatible {
                required: self.engine.keyboard_in_force(),
                offered: offered.map_or_else(
                    || UNDECLARED_TERMINAL.to_owned(),
                    crate::input::Encoders::describe,
                ),
            }),
            None => Err(WorkerError::UnknownAttachment {
                attachment: attachment_id.to_string(),
            }),
        }
    }

    /// Returns the host time contract this session's expiries are decided by.
    #[must_use]
    pub fn time(&self) -> &Arc<crate::action::time::TimeContract> {
        &self.time
    }

    /// Looks at the host's clocks and says what moved.
    ///
    /// Section 9 puts this before anything whose answer depends on an expiry. What the caller does
    /// with a discontinuity is revalidate the freshness resources it owns, which this session does
    /// not hold: the windows belong to the host that issued them. Anything the observation changed
    /// that a restarted host could not work out again is written down here, because the next thing
    /// to happen may be the crash that makes it matter.
    pub fn observe_time(&mut self) -> crate::action::time::Discontinuity {
        let time = Arc::clone(&self.time);
        let found = time.observe();
        self.persist_time(&time);
        found
    }

    /// Records that the freshness resources a discontinuity affected have been rechecked.
    pub fn note_leases_revalidated(&mut self) {
        let time = Arc::clone(&self.time);
        time.leases_revalidated();
    }

    /// Collects de-duplication records past the retention period, and says how many went.
    ///
    /// The host time contract decides whether it runs at all. Retention is expiry-based
    /// collection, and section 9 stops that while the wall clock cannot be proved: collecting
    /// against an unproved clock is how a rollback deletes something that had not expired.
    ///
    /// A failure is recorded against this session rather than returned. Collection is maintenance:
    /// nothing a caller asked for depends on it, the next run tries again, and recording the
    /// failure here rather than handing it back is what keeps the caller to one look at this
    /// session - a caller that took the lock again to record it would be waiting for the lock it
    /// was already holding.
    pub fn collect_expired(&mut self) -> usize {
        // Where a cleanup this session still owes is retried (one that failed at the enabling, or
        // that a reopened or unresolved session owes), on the same cadence as everything else this
        // pass does.
        if self.privacy_cleanup.owed() > 0 {
            self.retry_privacy_cleanup();
        }
        let permitted = self.time.may_collect_expired();
        let collected = match self.journal.as_mut() {
            Some(journal) => journal.prune_if_due(kr_ipc::now_ms(), permitted),
            None => Ok(0),
        };
        match collected {
            Ok(collected) => collected,
            Err(error) => {
                self.note_journal_failure(error);
                0
            }
        }
    }

    /// Records that the attention consumer has taken the receipts outbox through `after`.
    ///
    /// The result is the caller's to keep, and nothing is noted here: a failed acknowledgement is
    /// a delay and not a fault, the daemon asks again with its next request, and a caller that
    /// took the lock again to record it would wait for the lock it already holds. The attention
    /// page answers with no receipts for as long as it fails.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::JournalUnavailable`] when the write fails, or when this session has
    /// no journal.
    pub fn acknowledge_receipts(&mut self, after: u64) -> Result<()> {
        let Some(journal) = self.journal.as_mut() else {
            return Err(WorkerError::JournalUnavailable {
                detail: "this session has no journal, so the receipts a consumer has read cannot \
                         be recorded"
                    .to_owned(),
            });
        };
        journal.acknowledge_receipts(after)
    }

    /// Returns privacy mode's state.
    #[must_use]
    pub const fn privacy(&self) -> crate::privacy::PrivacyMode {
        self.privacy
    }

    // A delayed foreground look from before a discrepancy must not restore its name.
    fn name_generation(&self) -> crate::privacy::PrivacyGeneration {
        self.privacy_cleanup
            .expected_off
            .unwrap_or(self.privacy.generation())
    }

    fn privacy_unresolved(&self) -> bool {
        self.privacy_cleanup.unresolved.is_some()
    }

    /// Applies the environment's privacy generation to this session, turning privacy mode on.
    ///
    /// The generation is the environment's, recorded there first; this session applies the one it
    /// is given, so every session of an environment draws its boundary in the same place. A newer
    /// generation is written to this session's journal *before* any subsystem is touched, because
    /// a generation that was applied and not recorded would be a boundary a restart could not see,
    /// and a late result from before it would then be published. Then the content-bearing capture
    /// is fenced, the undispatched work is cancelled, and the retained local content is removed.
    ///
    /// The generation already in force, with privacy mode already on, is the same enabling again:
    /// the journal's record is left exactly as it is, because the attention heads it holds are the
    /// boundary, and the cleanup is taken again, so a step that failed is retried.
    ///
    /// It does not report completion. In-flight work is reconciled by
    /// [`Self::reconcile_privacy`], and until that says so this is an enabling rather than a
    /// finished cleanup.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::PreconditionFailed`] for an older generation, or for the generation
    /// in force while privacy mode is off, and [`WorkerError::JournalUnavailable`] when the
    /// generation cannot be recorded. Either way nothing has been fenced or removed: a privacy
    /// mode this host cannot write down is one it must not claim to be in.
    pub fn enable_privacy<'a>(
        &'a mut self,
        generation: crate::privacy::PrivacyGeneration,
        extra: &mut [&'a mut dyn crate::privacy::PrivacySubsystem],
    ) -> Result<crate::privacy::Enabling> {
        let now = kr_ipc::now_ms();
        if self
            .privacy_cleanup
            .expected_off
            .is_some_and(|off| generation <= off)
        {
            return Err(WorkerError::PreconditionFailed {
                detail: "the enabling must follow the latest reported privacy release".to_owned(),
            });
        }
        // The repaired row can predate this notice. Keep its original
        // timestamp and attention cutoffs when retrying the same enabling.
        let mut at = now;
        let mut recorded = false;
        if self.privacy_unresolved()
            && let Some(Ok(Some((record, time)))) =
                self.journal.as_ref().map(Journal::read_privacy_with_time)
        {
            if record.generation > generation.get()
                || (record.generation == generation.get() && !record.enabled)
            {
                return Err(WorkerError::PreconditionFailed {
                    detail: "the enabling conflicts with the recovered privacy record".to_owned(),
                });
            }
            if record.generation == generation.get() {
                recorded = true;
                at = time;
            }
        }
        let mut privacy = self.privacy;
        match privacy.enter(generation, at) {
            crate::privacy::Standing::Refused => {
                return Err(WorkerError::PreconditionFailed {
                    detail: format!(
                        "privacy generation {} does not follow the generation {} this session \
                         holds {}",
                        generation.get(),
                        self.privacy.generation().get(),
                        if self.privacy.is_enabled() {
                            "with privacy mode on"
                        } else {
                            "with privacy mode off"
                        }
                    ),
                });
            }
            crate::privacy::Standing::Current => {}
            crate::privacy::Standing::Newer => {
                let id = self.id();
                let Some(journal) = self.journal.as_mut() else {
                    return Err(WorkerError::JournalUnavailable {
                        detail: "this session has no journal, so a privacy generation cannot be \
                                 recorded"
                            .to_owned(),
                    });
                };
                let summary = Arc::clone(&self.published);
                let published = summary.change_privacy();
                if recorded {
                    journal.remove_session_application(id)?;
                } else {
                    journal.record_privacy(generation.get(), true, now)?;
                }
                self.privacy = privacy;
                self.privacy_cleanup.expected_off = None;
                self.forget_application();
                published.commit(privacy.generation());
                // What the shell's questions named for the line that ran before is the line's own
                // content, and goes with the records.
                self.answered = Answered::default();
            }
        }

        // The question ledger is the service's rather than the session's, so the count of live
        // pending questions and approvals comes from the caller with its own subsystems. What is
        // reported here is what this session can see, which is none of them.
        let pending = 0;
        let mut history =
            crate::privacy::RetainedHistory::over(&mut self.history, &mut self.engine);
        let mut receipts = crate::privacy::ReceiptMetadata::over(self.journal.as_mut(), pending);
        let mut facts =
            crate::description_facts::DescriptionFactsPrivacy::over(self.description_facts.clone());
        let mut commands =
            crate::command_records::CommandRecordsPrivacy::over(&mut self.command_records);
        let mut observation = self
            .observation
            .clone()
            .map(crate::broker::observation::ObservationPrivacy::over);
        let mut subsystems: Vec<&mut dyn crate::privacy::PrivacySubsystem> =
            vec![&mut history, &mut receipts, &mut facts, &mut commands];
        if let Some(observation) = observation.as_mut() {
            subsystems.push(observation);
        }
        for subsystem in extra.iter_mut() {
            subsystems.push(&mut **subsystem);
        }
        let enabling = self
            .privacy
            .apply(&mut subsystems, self.privacy.enabled_at_ms().unwrap_or(now));
        // What each of this session's own two could not finish, kept apart so the retry of one
        // never settles the other, and kept here because the hooks are gone after this call.
        let owed = |name: &str| {
            enabling
                .unfinished(name)
                .map(|unfinished| unfinished.unavailable.reason().to_owned())
        };
        self.privacy_cleanup = PrivacyCleanup {
            // A recorded enabling authorises the cleanup.
            unresolved: None,
            expected_off: None,
            history: owed("history"),
            receipts: owed("receipts"),
        };
        // The fence stands for as long as the removal is owed: a discard that met a write in
        // flight, or left a segment it could not unlink, leaves the output where it was, and no
        // reader is told of it.
        self.history
            .set_discard_owed(self.privacy_cleanup.history.is_some());
        self.settle_receipt_fence();
        Ok(enabling)
    }

    /// Applies the privacy state this session is launched under, before its shell starts.
    ///
    /// A session created while privacy mode is on is told so in its launch specification, and this
    /// is where it takes it: the generation is recorded and retention is fenced before the shell
    /// can print anything, so nothing the shell prints is ever retained and the session does not
    /// wait for the daemon's next notice to be private. The daemon still tells it the generation,
    /// which finds it already holding it ([`Self::enable_privacy`]); what that notice adds is the
    /// attention store's part, which has nothing to fence before the session is served.
    ///
    /// A fresh journal already holds the launch generation when privacy is off. Recovery
    /// respects a matching record and finishes any recorded enabling before release.
    ///
    /// # Errors
    ///
    /// Refuses a contradictory record, an unfinished release or an enabling that cannot be
    /// recorded. A new session must confirm the launch generation before it starts.
    pub fn take_launch_privacy(
        &mut self,
        launched: &kr_protocol::worker::PrivacyLaunch,
    ) -> Result<()> {
        let generation = crate::privacy::PrivacyGeneration::new(launched.generation.get());
        if self.privacy_unresolved() && !self.recovered {
            return Err(WorkerError::JournalUnavailable {
                detail: "the launch privacy record could not be read".to_owned(),
            });
        }
        if launched.enabled {
            self.enable_privacy(generation, &mut []).map(|_| ())
        } else if self.privacy_unresolved() && self.privacy_cleanup.expected_off.is_none() {
            self.privacy_cleanup.expected_off = Some(generation);
            self.published.forget_names(generation);
            Ok(())
        } else if !self.privacy_unresolved()
            && !self.privacy.is_enabled()
            && self.privacy.generation() == generation
        {
            Ok(())
        } else {
            self.disable_privacy(generation).map(|_| ())
        }
    }

    /// Asks whether privacy mode's cleanup has finished.
    ///
    /// A failed removal remains unavailable until its store accepts a retry. A batch in
    /// the observation pump can outlive the removal of every retained window, so count
    /// that work alongside the subsystems the caller owns.
    #[must_use]
    pub fn reconcile_privacy(
        &self,
        extra: &[&dyn crate::privacy::PrivacySubsystem],
    ) -> crate::privacy::Completion {
        let (mut outstanding, mut unavailable) =
            crate::privacy::PrivacyMode::reconcile(extra).into_parts();
        if self.privacy.is_enabled()
            && let Some(lane) = &self.observation
        {
            let observation =
                crate::broker::observation::ObservationPrivacy::over(Arc::clone(lane));
            let (batches, errors) =
                crate::privacy::PrivacyMode::reconcile(&[&observation]).into_parts();
            outstanding.extend(batches);
            unavailable.extend(errors);
        }
        unavailable.extend(self.privacy_cleanup.unavailable());
        crate::privacy::Completion::from_parts(outstanding, unavailable)
    }

    /// Returns why this session's own privacy cleanup could not finish, when it could not.
    #[must_use]
    pub fn privacy_cleanup_failure(&self) -> Option<String> {
        self.privacy_cleanup.describe()
    }

    /// Applies the environment's privacy generation to this session, turning privacy mode off and
    /// starting retention again.
    ///
    /// Nothing omitted while it was on is reconstructed, and the generation is the new one the
    /// environment recorded, so a late result from the private interval is still refused. The
    /// generation already in force, with privacy mode already off, changes nothing and answers
    /// `None`. What it answers otherwise carries the instant sampled where the turn-off began,
    /// which is earlier than the boundary of the commands the session keeps: that boundary is read
    /// again where retention resumes, after the cleanup, and is not returned.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::PreconditionFailed`] for an older generation, a conflict at the
    /// current one or an unexplained release, and [`WorkerError::JournalUnavailable`] while this
    /// session's own cleanup is unfinished or when the change cannot be recorded.
    pub fn disable_privacy(
        &mut self,
        generation: crate::privacy::PrivacyGeneration,
    ) -> Result<Option<crate::privacy::Resumed>> {
        let now = kr_ipc::now_ms();
        // Never let the retry release content on evidence older than this notice.
        if self.privacy_unresolved()
            && self
                .privacy_cleanup
                .expected_off
                .is_none_or(|off| generation > off)
        {
            self.privacy_cleanup.expected_off = Some(generation);
            self.forget_application();
        }
        // A cleanup this host still owes is tried once more before privacy mode is turned off: a
        // cleanup that finishes now is one fewer reason to refuse.
        self.retry_privacy_cleanup();
        let mut privacy = self.privacy;
        let (standing, resumed) = privacy.leave(generation, now);
        if standing == crate::privacy::Standing::Refused {
            return Err(WorkerError::PreconditionFailed {
                detail: format!(
                    "privacy generation {} does not follow the generation {} this session \
                     holds {}",
                    generation.get(),
                    self.privacy.generation().get(),
                    if self.privacy.is_enabled() {
                        "with privacy mode on"
                    } else {
                        "with privacy mode off"
                    }
                ),
            });
        }
        // A cleanup this host still owes is content privacy mode was asked to remove and has not.
        // Turning privacy mode off over it would resume retention beside an unfinished purge:
        // output kept afterwards would join the history the purge is still owed, and a restart
        // would lose the obligation altogether. So the refusal stands until the cleanup finishes,
        // and the maintenance tick is what finishes it. The same change asked for again is
        // refused on the same terms: a session that still owes cleanup does not answer that
        // privacy mode is off and nothing is left to do.
        if let Some(owed) = self.privacy_cleanup.describe() {
            return Err(WorkerError::JournalUnavailable {
                detail: format!(
                    "privacy mode is not turned off while its own cleanup is unfinished: {owed}"
                ),
            });
        }
        if standing == crate::privacy::Standing::Current {
            return Ok(None);
        }
        let summary = self.published();
        let published = summary.change_privacy();
        if !self.privacy.is_enabled() {
            // The controller cannot release a live worker that still owes an enabling. Do not
            // invent that enabling or purge the stores on the strength of a gap.
            let detail = format!(
                "privacy was already off at generation {} before the release at generation {}. Enable privacy again before resuming retention",
                self.privacy.generation().get(),
                generation.get()
            );
            self.privacy_cleanup = PrivacyCleanup {
                unresolved: Some(UnresolvedPrivacy::Disputed(detail.clone())),
                expected_off: Some(generation),
                ..PrivacyCleanup::default()
            };
            self.history.stop_retaining();
            self.history.set_discard_owed(true);
            self.engine.set_history_kept(false);
            self.settle_receipt_fence();
            self.description_facts.suspend();
            if let Some(lane) = &self.observation {
                lane.suspend_retention();
            }
            self.answered = Answered::default();
            self.forget_application();
            return Err(WorkerError::PreconditionFailed { detail });
        }
        if self
            .observation
            .as_ref()
            .is_some_and(|lane| lane.batches_in_flight() > 0)
        {
            return Err(WorkerError::JournalUnavailable {
                detail: "an observation batch is still in flight. Retry the privacy release"
                    .to_owned(),
            });
        }
        // Recorded before retention starts again, for the reason enabling records first: a
        // boundary this host could not write down is one a restart cannot see.
        if let Some(journal) = self.journal.as_mut() {
            journal.record_privacy(generation.get(), false, now)?;
        }
        self.privacy = privacy;
        self.settle_receipt_fence();
        self.forget_application();
        published.commit(privacy.generation());
        self.resume_retaining();
        // Read here, after the cleanup and the journal's write and not with the reading above:
        // a command the shell accepted while this was being applied is not one of the time after.
        self.command_records.note_resumed(kr_ipc::now_ms());
        // Capture starts again from this moment, into a record of its own: nothing from before is
        // brought back.
        self.description_facts.release(generation);
        if let Some(lane) = self.observation.as_ref() {
            lane.set_private(false);
        }
        Ok(resumed)
    }

    /// Repeats the initial privacy read after launch to exercise a delayed foreground look.
    #[cfg(feature = "testing")]
    pub fn repeat_initial_privacy_read_for_test(&mut self) {
        if self
            .journal
            .as_ref()
            .and_then(|journal| journal.read_privacy().ok().flatten())
            .is_none()
        {
            self.privacy_cleanup = PrivacyCleanup::unresolved("the privacy state cannot be read");
            self.history.stop_retaining();
            self.history.set_discard_owed(true);
            self.engine.set_history_kept(false);
            self.settle_receipt_fence();
            self.description_facts.fence(self.privacy.generation());
            self.forget_application();
        }
    }

    /// Tries to leave a journal fault, and clears what this session says about it.
    ///
    /// There is one durability state, and this is what keeps it one: the journal's condition and
    /// the reason this session reports are set and cleared together. A session that had recovered
    /// its store and still reported `volatile` would be telling a caller its receipts were not
    /// being kept when they were.
    pub fn recover_journal(&mut self) -> Option<crate::persistence::fault::RecoveryGap> {
        if self.health.condition().is_healthy() {
            return None;
        }
        let now = kr_ipc::now_ms();
        // The journal clears the condition itself, once it has written the gap down and, for a
        // store whose content it could not read, once the store says its pages are sound. There
        // is nothing else here to clear: what this session reports is that same condition.
        self.journal
            .as_mut()
            .and_then(|journal| journal.recover(now).ok().flatten())
    }

    /// Retries whatever this session's own privacy cleanup still owes.
    ///
    /// Each obligation is cleared only by its own success. A receipt that settles while privacy
    /// mode is on is committed without its content ([`crate::journal::Journal::settle`]), so
    /// nothing is owed for it: what is owed is the removal from receipts that settled before.
    fn retry_privacy_cleanup(&mut self) {
        // The state first, because what the other two owe depends on it. A journal this host
        // still cannot open leaves every obligation where it is rather than clearing one of them
        // on the strength of work it could not do.
        // A later off row cannot prove that the intervening private
        // interval was cleaned up. Only a new enabling can do that.
        if matches!(
            self.privacy_cleanup.unresolved,
            Some(UnresolvedPrivacy::Disputed(_))
        ) {
            return;
        }
        if self.privacy_unresolved() {
            match self
                .journal
                .as_ref()
                .map(crate::journal::Journal::read_privacy)
            {
                Some(Ok(Some(recorded))) => {
                    let generation = crate::privacy::PrivacyGeneration::new(recorded.generation);
                    if self
                        .privacy_cleanup
                        .expected_off
                        .is_some_and(|expected| recorded.enabled || generation != expected)
                    {
                        return;
                    }
                    let summary = self.published();
                    let published = summary.change_privacy();
                    self.privacy =
                        crate::privacy::PrivacyMode::restored(generation, recorded.enabled);
                    self.privacy_cleanup.unresolved = None;
                    self.privacy_cleanup.expected_off = None;
                    self.forget_application();
                    published.commit(generation);
                    if let Some(lane) = self.observation.as_ref() {
                        lane.set_private(self.privacy.is_enabled());
                    }
                    if !self.privacy.is_enabled() {
                        // The state reads as off: privacy mode was never on here, or its removal
                        // finished before it was turned off, so what this session holds was never
                        // private. The history and the receipts stay whole, retention starts again
                        // as it does when privacy mode is turned off, and the fence falls. Capture
                        // of the description's facts, which stopped at the open for the same
                        // reason, starts again into a record of its own.
                        self.privacy_cleanup.history = None;
                        self.privacy_cleanup.receipts = None;
                        self.description_facts.release(self.privacy.generation());
                        self.resume_retaining();
                        self.history.set_discard_owed(false);
                        self.settle_receipt_fence();
                        return;
                    }
                }
                // Still unreadable, or still no journal to read. Nothing below runs.
                Some(Ok(None) | Err(_)) | None => return,
            }
        }
        self.discard_history_if_owed();
        if self.privacy_cleanup.receipts.is_some() {
            match self
                .journal
                .as_mut()
                .map(crate::journal::Journal::redact_settled_content)
            {
                Some(Ok(_)) => self.privacy_cleanup.receipts = None,
                Some(Err(error)) => self.privacy_cleanup.receipts = Some(error.to_string()),
                // A session that has never had a journal has no receipt content to remove; one
                // whose journal could not be opened has not reached this arm, because the
                // unresolved obligation above returns first.
                None => self.privacy_cleanup.receipts = None,
            }
            self.settle_receipt_fence();
        }
    }

    /// Starts retaining output again from this moment: the history, and the rows the canonical
    /// grid keeps above the live screen. Neither brings back what it did not keep.
    fn resume_retaining(&mut self) {
        self.history.resume_retaining();
        self.grid_fenced = self.history.private_at(self.engine.output_cursor());
        if !self.grid_fenced {
            self.engine.set_history_kept(true);
        }
    }

    /// Finishing cleanup does not turn privacy off.
    fn settle_receipt_fence(&mut self) {
        let fenced = self.privacy.is_enabled()
            || self.privacy_cleanup.unresolved.is_some()
            || self.privacy_cleanup.receipts.is_some();
        if let Some(journal) = self.journal.as_mut() {
            journal.set_content_fenced(fenced);
        }
    }

    /// Removes the retained output when that is still owed, and says nothing when it is not.
    ///
    /// The privacy call after its wait, the pump after the write it waited for, the appender at its
    /// next append and the maintenance pass all make the discard here, so each asks the one
    /// question first: is the removal still owed. A session that cannot read whether privacy mode
    /// is on owes it only once it can, and one whose privacy mode was turned off after the removal
    /// finished owes nothing, so a late caller removes none of the output kept since. It never
    /// waits: a write in flight leaves the removal owed.
    pub fn discard_history_if_owed(&mut self) {
        if self.privacy_cleanup.unresolved.is_some() || self.privacy_cleanup.history.is_none() {
            return;
        }
        let discarded = self.history.discard_retained();
        self.privacy_cleanup.history = discarded.left_behind;
        self.history
            .set_discard_owed(self.privacy_cleanup.history.is_some());
    }

    /// Returns the handle that watches the spool's writes, when a discard has met one in flight.
    #[must_use]
    pub(crate) fn deferred_discard_watch(&self) -> Option<crate::history::SpoolWriteWatch> {
        self.history.deferred_discard_watch()
    }

    /// Sets the time of the only spool segment in a retention test.
    #[cfg(feature = "testing")]
    pub fn set_segment_time(&mut self, at: kr_protocol::scalars::TimestampMs) {
        self.history.set_segment_time(at);
    }

    /// Returns the handle to the time index of this session's output, for a pass of maintenance to
    /// write beyond the session's lock.
    #[must_use]
    pub fn output_time_index(&self) -> Option<crate::output_times::TimeIndex> {
        self.history.time_index()
    }

    /// Applies section 20's output retention, on the host's own maintenance cadence.
    ///
    /// The host-wide figure is measured from the environment's whole spool directory rather than
    /// asked for, because that directory is what the 1 GiB bound is about and this host can read
    /// it. It is a reading rather than an authority: a directory this host cannot read counts as
    /// nothing, which under-reports and therefore evicts less rather than more, and a session
    /// whose spool is configured somewhere else reads that other directory's contents instead.
    pub fn collect_output(&mut self) -> Vec<crate::persistence::retention::Eviction> {
        self.collect_output_under(crate::persistence::retention::OutputRetention::DEFAULT)
    }

    /// Returns whether the last output retention pass found the host over its cap while another
    /// session held the lock on it, so that it gave up nothing for the cap.
    #[must_use]
    pub const fn output_awaits_the_host_cap_lock(&self) -> bool {
        self.history.awaits_the_host_cap_lock()
    }

    /// Returns what the last output retention pass has to say about the output it left, for the
    /// host to write once it has let go of this session.
    ///
    /// The session does not write it: the volume that made a pass leave output behind may well
    /// refuse the write too, and a standard error that has stopped draining holds a write for as
    /// long as it stands, so a write made here would hold the session, and with it a person's
    /// stop, for that long.
    #[must_use]
    pub fn output_pass_report(&self) -> OutputPassReport {
        OutputPassReport {
            reason: self.history.left_behind().map(str::to_owned),
            age_applied: self.output_age_applied,
        }
    }

    /// Applies output retention under `retention`, which is section 20's own figures for the
    /// host's pass and other ones for a test.
    pub fn collect_output_under(
        &mut self,
        retention: crate::persistence::retention::OutputRetention,
    ) -> Vec<crate::persistence::retention::Eviction> {
        // Section 9 stops expiry-based collection while the wall clock cannot be proved, and
        // removing output because it is seven days old is exactly that. The caps are applied
        // either way: they are about bytes rather than about time.
        let age_permitted = self.time.may_collect_expired();
        self.collect_output_with(retention, age_permitted)
    }

    /// Applies the two byte caps of output retention, the session's own and the host's, and
    /// removes nothing by age.
    ///
    /// This is for a pass that is not preceded by a look at the clocks: whether the wall clock can
    /// be proved is decided by that look, and a pass without it would act on a verdict that the
    /// platform's time service may have withdrawn since.
    pub fn collect_output_for_the_caps(&mut self) -> Vec<crate::persistence::retention::Eviction> {
        self.collect_output_with(
            crate::persistence::retention::OutputRetention::DEFAULT,
            false,
        )
    }

    fn collect_output_with(
        &mut self,
        retention: crate::persistence::retention::OutputRetention,
        age_permitted: bool,
    ) -> Vec<crate::persistence::retention::Eviction> {
        let now = kr_ipc::now_ms();
        let taken = match self
            .config
            .spool_directory
            .as_deref()
            .and_then(std::path::Path::parent)
        {
            Some(spools) => {
                self.history
                    .apply_retention_to_host(spools, retention, now, age_permitted)
            }
            None => {
                let held = self.history.retained_bytes();
                self.history
                    .apply_retention(retention, held, now, age_permitted)
            }
        };
        self.output_age_applied = age_permitted;
        taken
    }

    /// Writes down what the time contract has to survive a restart, when it has changed.
    fn persist_time(&mut self, time: &crate::action::time::TimeContract) {
        if !time.unsaved() {
            return;
        }
        let (state, generation) = time.durable_state();
        let recorded = self
            .journal
            .as_mut()
            .map(|journal| journal.record_host_time(&state));
        match recorded {
            Some(Ok(())) => time.note_saved(generation),
            // A host that cannot write down an unresolved clock or an expired object still holds
            // both in memory. What it loses is the restart, and that is what the recorded failure
            // says: this session's durability is no longer what it claimed.
            Some(Err(error)) => self.note_journal_failure(error),
            None => {}
        }
    }

    /// Returns the private journal for reading, when one is available.
    ///
    /// The pre-dispatch revalidation reads it and writes nothing, so it takes this rather than the
    /// mutable one: what it decides is whether a mutation may be admitted at all, which is a
    /// question about the journal's current contents.
    #[must_use]
    pub const fn journal(&self) -> Option<&Journal> {
        self.journal.as_ref()
    }

    /// Returns the private journal for writing, when one is available.
    pub fn journal_mut(&mut self) -> Option<&mut Journal> {
        self.journal.as_mut()
    }

    /// Returns the durability condition this session publishes.
    ///
    /// The handle is shared and outlives the session's lock, so a subsystem that has to fence
    /// rich work while the journal is faulted holds it rather than asking each time.
    #[must_use]
    pub fn health(&self) -> &Arc<crate::persistence::fault::JournalHealth> {
        &self.health
    }

    /// Returns what this session may do under the condition its journal is in.
    #[must_use]
    pub fn durability_posture(&self) -> crate::persistence::fault::DurabilityPosture {
        self.health.posture()
    }

    /// Returns why the journal is unavailable, when it is.
    #[must_use]
    pub fn journal_failure(&self) -> Option<String> {
        self.health
            .condition()
            .fault()
            .map(|fault| fault.detail.clone())
    }

    /// Returns the final closure record once the session has closed.
    #[must_use]
    pub fn closure(&self) -> Option<&ClosureRecord> {
        self.closure.as_ref()
    }

    /// Begins closure, or reports the closure already under way.
    ///
    /// The reply is built before any process is signalled, because the caller may be inside the
    /// group about to be stopped.
    pub fn begin_close(&mut self, reason: ClosureReason) -> CloseAcceptance {
        let shared = Arc::clone(&self.input);
        let mut input = shared.lock();
        match input.state() {
            SessionState::Closed => {
                drop(input);
                CloseAcceptance {
                    state: SessionState::Closed,
                    durability: self.durability(),
                    closure: self.closure.clone(),
                    initiated: false,
                }
            }
            SessionState::Closing => {
                drop(input);
                CloseAcceptance {
                    state: SessionState::Closing,
                    durability: self.durability(),
                    closure: None,
                    initiated: false,
                }
            }
            SessionState::Creating | SessionState::Live => {
                // Atomic admission: the state changes before anything else, so input is rejected
                // from here on and a second request joins this closure instead of starting a
                // second one. Nothing is signalled yet. The caller may itself be inside the
                // process group about to be stopped, and section 7 gives it its acceptance first.
                input.set_state(SessionState::Closing);
                self.closing_reason = Some(reason);
                // Input is rejected from here, and that has to reach bytes already handed to the
                // writer as well as the ones not yet accepted. Releasing the lease moves the fence,
                // so a keystroke queued a moment before the close is dropped rather than typed into
                // a shell that is being stopped. It is done in the same hold of the input domain as
                // the state, so the recogniser's timer finds no prefix to forward and no lease to
                // forward it under.
                let queue = input
                    .holder()
                    .map_or(0, |holder| input.release_attachment(holder));
                let prefix = input.close_framing_for_takeover().discarded_prefix.len() as u64;
                let _ = self
                    .end_lease(&mut input, queue.saturating_add(prefix))
                    .left;
                // The root editor's machine hears it too: a fence is invalidated, a launch the
                // reader is still deciding is revoked and its caller answered, and whatever is held
                // is discarded rather than typed into a shell that is being stopped.
                let mut owed = Vec::new();
                if let Some(driver) = input.fence_mut() {
                    let effects = driver.session_closing();
                    owed.extend(input.apply_effects_at_an_end(effects).owed);
                }
                drop(input);
                #[cfg(feature = "testing")]
                self.close_tail_stall.stand();
                // Nothing new is started inside a closing session, so no backend waits for one.
                // The instances it is ending are announced as ended now, while every view is still
                // attached, so no list this session keeps names a program it is ending. Retiring a
                // backend waits for a launch that is in step, which the input domain never waits
                // for.
                let ended = self
                    .command_backends
                    .as_ref()
                    .map(|backends| backends.close())
                    .unwrap_or_default();
                for instance in ended {
                    self.announce_instance(instance);
                }
                self.carry_out(owed, &mut FenceOutcome::default());
                self.pump_replies();
                // The admission is published last, after the calls above that can wait for a disk:
                // until then the published summary is older than the domain's state, which a read
                // that cannot take the session takes its answer's state from.
                self.publish_summary();
                CloseAcceptance {
                    state: SessionState::Closing,
                    durability: self.durability(),
                    closure: None,
                    initiated: true,
                }
            }
        }
    }

    /// Asks the owned process group to stop.
    ///
    /// This is deliberately separate from [`Session::begin_close`]: the acceptance reaches the
    /// caller before anything is signalled, because the caller is often a command running inside
    /// the group.
    ///
    /// # Errors
    ///
    /// Returns an error when the signal cannot be sent.
    pub fn request_stop(&mut self) -> Result<()> {
        // Everything the boundary holds is asked to stop, not only the root. A shell that has
        // already exited leaves descendants behind, and they are what this reaches.
        self.observe_owned();
        let outcome = match self.shell.as_mut() {
            Some(shell) => shell.request_stop(),
            None => Ok(()),
        };
        if let Some(owned) = self.owned.as_ref() {
            crate::ownership::request_stop(owned);
        }
        #[cfg(feature = "testing")]
        if self.stop_requested.is_none() {
            self.stop_requested = Some(std::time::Instant::now());
        }
        outcome
    }

    /// Returns when [`Session::request_stop`] first made its request, for this host's own tests:
    /// the moment is taken once the shell and the owned processes have been asked, before the call
    /// returns, so a closure counts the five seconds it allows before force from no earlier than
    /// this. It compiles to nothing without the `testing` feature, and no shipped build enables
    /// it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn stop_requested_at(&self) -> Option<std::time::Instant> {
        self.stop_requested
    }

    /// Forces whatever is left of the owned group to stop.
    ///
    /// The owned processes are forced to stop whatever became of the root shell, because a shell
    /// that cannot be asked after is no reason to leave its descendants running.
    ///
    /// # Errors
    ///
    /// Returns an error when the root shell's status cannot be read or the signal to it cannot be
    /// sent.
    pub fn force_close(&mut self) -> Result<bool> {
        self.observe_owned();
        let remaining = self
            .owned
            .as_ref()
            .is_some_and(|owned| !owned.surviving().is_empty());
        // Recorded before any signal, while the kernel still names the processes force is being
        // used on. Afterwards there would be nothing left to mark.
        if let Some(owned) = self.owned.as_mut() {
            owned.note_forced_now();
        }
        // A shell whose status cannot be read may be running, so it is signalled as well. Where a
        // process is named by an identifier, the identity recorded for it is checked before any
        // signal, so one that has ended is skipped.
        let shell = self
            .shell
            .as_mut()
            .map_or(Ok(()), |shell| match shell.try_wait() {
                Ok(Some(_)) => Ok(()),
                Ok(None) => shell.force_stop(),
                Err(error) => {
                    let _ = shell.force_stop();
                    Err(error)
                }
            });
        if let Some(owned) = self.owned.as_ref() {
            crate::ownership::force_stop(owned);
        }
        shell.map(|()| remaining)
    }

    /// Ends the root shell this session launched, and what the session owns, and waits for the
    /// shell to go for at most `within`. Returns whether the shell is known to have ended.
    ///
    /// A start that fails after the launch has no closure to do it, because nothing reads or writes
    /// the terminal. The shell is forced to stop and, when it was signalled, waited for. A shell the
    /// kernel will not describe is not signalled and is not waited for, and one that is not seen to
    /// end within the bound is given up on: neither is known to have ended. A session that launched
    /// no shell has nothing to end.
    pub fn end_launched_shell(&mut self, within: Duration) -> bool {
        if self.force_close().is_err() {
            return false;
        }
        self.wait_root_ended_for(within)
    }

    /// Waits, for at most `within`, until the root shell has ended, and returns whether it has. A
    /// session that launched none has ended it already.
    ///
    /// This blocks the thread it is called on, and is for a session that has no runtime yet. A
    /// runtime waits through [`SessionRuntime::root_ended_within`].
    ///
    /// [`SessionRuntime::root_ended_within`]: crate::runtime::SessionRuntime::root_ended_within
    pub fn wait_root_ended_for(&mut self, within: Duration) -> bool {
        let until = Instant::now() + within;
        loop {
            if self.root_has_ended() {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether the root shell has ended, which is true of a session that launched none.
    ///
    /// The shell's exit is kept as the closure will read it, so asking does not take it from the
    /// record.
    pub fn root_has_ended(&mut self) -> bool {
        let exit = match self.shell.as_mut().map(RootShell::try_wait) {
            None => return true,
            Some(Ok(Some(exit))) => exit,
            Some(_) => return false,
        };
        self.root_exit.get_or_insert(exit);
        true
    }

    /// Writes the final record and moves the session to `closed`.
    ///
    /// Which processes were forced is recorded where force was applied, not here: by the time this
    /// runs, the ones force actually ended are gone and there is nothing left to mark.
    pub fn finish_close(&mut self) -> ClosureRecord {
        let exit = self.root_exit.clone().or_else(|| {
            self.shell
                .as_mut()
                .and_then(|shell| shell.try_wait().ok().flatten())
        });
        let reason = self.closing_reason.unwrap_or(ClosureReason::CloseRequested);
        self.record_closure_with(reason, exit)
    }

    /// Checks whether the root shell has ended, and records the closure if it has.
    ///
    /// This watches the child itself rather than the terminal. A descendant can keep the terminal
    /// open after the shell exits, and a read error on the terminal is not proof of death, so the
    /// two are observed separately.
    pub fn poll_root_exit(&mut self) -> bool {
        if self.state() == SessionState::Closed {
            return false;
        }
        let exit = match self.shell.as_mut().map(RootShell::try_wait) {
            Some(Ok(Some(exit))) => exit,
            _ => return false,
        };
        self.root_exit.get_or_insert(exit.clone());
        if self.state() == SessionState::Closing {
            // A closure already under way finishes through its own sequence, which stops the rest
            // of what the session owns and drains output before it writes the record.
            return false;
        }
        // A root shell that ends on its own is a closure like any other: it goes through the same
        // admission, so the lease is released, a paste the old lease left open is closed and the
        // input fence moves, and then through the same sequence, so descendants are still stopped
        // and output is still drained. Committing the record here would skip all of it.
        let reason = if exit.signalled() {
            ClosureReason::RootSignal
        } else {
            ClosureReason::RootExit
        };
        self.begin_close(reason).initiated
    }

    /// Records that the root shell ended on its own.
    ///
    /// An explicit `exit`, an end of file at the root prompt or a crash all close the session.
    /// KalaReach never restarts the shell.
    pub fn note_shell_exit(&mut self, exit: ShellExit) -> ClosureRecord {
        let reason = if exit.signalled() {
            ClosureReason::RootSignal
        } else {
            ClosureReason::RootExit
        };
        if self.state() == SessionState::Live || self.state() == SessionState::Creating {
            self.input.lock().set_state(SessionState::Closing);
            self.closing_reason = Some(reason);
        }
        self.record_closure_with(self.closing_reason.unwrap_or(reason), Some(exit))
    }

    fn record_closure(&mut self, reason: ClosureReason, exit: Option<ShellExit>) -> ClosureRecord {
        self.record_closure_with(reason, exit)
    }

    fn record_closure_with(
        &mut self,
        reason: ClosureReason,
        exit: Option<ShellExit>,
    ) -> ClosureRecord {
        if let Some(existing) = self.closure.clone() {
            return existing;
        }
        // The engine holds the last character of a run back until the output goes quiet, in case
        // a combining mark follows it. Nothing follows a session that is closing, so what it holds
        // is final: it is settled and delivered here, before the closure is, which is what lets
        // the closure follow every byte of output an attachment is owed.
        if self.check_output(0).is_ok() {
            let _ = self.quiesce_output();
        }
        // One last look before the record is written, so a process that started late is still
        // accounted for.
        self.observe_owned();
        // The times the output was produced at are written before the closure is, so a reader that
        // finds the closure finds them. This is the one write of the index made with the session
        // held: the session has stopped producing output, so nothing waits on it, and the worker
        // may exit as soon as the closure is delivered. A write that fails leaves the output
        // without times, which a reader is told, and is not a failure of the closure.
        let _ = self.history.flush_times();
        // Every record of an agent ends with the session, in order, before the session's last row:
        // a wait that stood is ended, and its item with it. A worker that is killed writes nothing
        // here, and the control daemon ends such an item itself.
        if let Some(agents) = &self.agents {
            agents.end_all();
        }
        // What the session's own work queued is written before the closure is, so a reader that
        // finds the closure finds every agent turn that ended and every command that failed. A
        // record the journal refuses stays queued and is lost with the worker, which the closure
        // says by being volatile.
        let flushed = self.write_session_notices();
        // Only confirmed terminations are listed, and coverage follows the boundary this host
        // actually has rather than the outcome it would prefer. A terminal process group cannot
        // see a descendant that left it, so a host with only that never reports complete.
        let (terminated, surviving, coverage) = self.owned.as_ref().map_or_else(
            || (Vec::new(), Vec::new(), OwnershipCoverage::Incomplete),
            |owned| {
                (
                    owned.terminated(),
                    owned.surviving_resources(),
                    owned.coverage(),
                )
            },
        );
        let mut record = ClosureRecord {
            session_id: self.config.session_id,
            session_epoch: self.config.session_epoch,
            reason,
            root_exit_code: Nullable(
                exit.as_ref()
                    .filter(|exit| !exit.signalled())
                    .map(|exit| U64::new(u64::from(exit.code))),
            ),
            root_signal: Nullable(exit.as_ref().and_then(|exit| exit.signal.as_ref()).cloned()),
            terminated,
            surviving,
            ownership_coverage: coverage,
            durability: self.durability(),
            closed_at_ms: kr_ipc::now_ms(),
        }
        // The lists are held to a budget here, once, so the record that is stored, sent to every
        // attachment and answered to a close is one that a connection can carry. The coverage
        // above was read from the whole lists and stays as it is.
        .bounded(CLOSURE_BUDGET_BYTES);
        record.durability = self.commit_closure(&record);
        if !flushed {
            record.durability = Durability::Volatile;
        }
        self.input.lock().set_state(SessionState::Closed);
        self.input.lock().put_application_state(None);
        self.application = None;
        self.closure = Some(record.clone());
        self.publish_summary();
        // Every attachment is told, behind whatever output it was still owed, and one that has not
        // subscribed yet is owed it until it does or leaves. This is the only place a session
        // becomes closed, so every closure reaches every attachment through here; and nothing is
        // admitted to a closed session, so no attachment arrives after it.
        let attachments: Vec<AttachmentId> = self
            .attachments
            .iter()
            .map(|attachment| attachment.id)
            .collect();
        self.hub.close(&record, attachments);
        record
    }

    /// Returns the closure notices this session's attachments are still owed.
    ///
    /// A worker waits on them before it exits, so the connections it would take with it have been
    /// sent how the session ended first.
    #[must_use]
    pub fn closure_deliveries(&self) -> Arc<crate::output::ClosureDeliveries> {
        self.hub.closure_deliveries()
    }

    /// Writes the closure record to the journal and reports whether it was recorded durably.
    ///
    /// Storage failure never blocks an authorised stop. What it changes is the answer the host
    /// gives: a closure that could not be written says `volatile` rather than claiming durability
    /// it does not have.
    ///
    /// The session's own connection keeps writing to the file it opened after that file was moved
    /// or replaced, so a write that succeeded is not enough: the path must still name the journal
    /// the session made, or the record is in a file nothing will read. The failure is noted as any
    /// other, so the closure and the session's durability answer the same.
    fn commit_closure(&mut self, record: &ClosureRecord) -> Durability {
        let Some(journal) = self.journal.as_mut() else {
            return Durability::Volatile;
        };
        match journal
            .record_closure(record)
            .and_then(|()| journal.verify_launch_file())
        {
            Ok(()) => Durability::Durable,
            Err(error) => {
                self.note_journal_failure(error);
                Durability::Volatile
            }
        }
    }

    /// Records that a durable write failed.
    ///
    /// The journal stays open, because a later write may well succeed and the de-duplication
    /// records in it are still the session's. What changes is the answer the host gives about
    /// durability, which stops being a claim the session cannot support.
    pub fn note_journal_failure(&mut self, detail: impl std::fmt::Display) {
        // There is one durability state, and it is the seam: what this session reports and what a
        // subsystem reads to fence rich work are the same answer. The journal's own paths
        // classify from the store's result code and have already published; this covers what
        // reaches the session another way, which is a caller that decided a write had failed from
        // the refusal it was given.
        self.health.note_write_failed(detail.to_string());
    }

    fn durability(&self) -> Durability {
        if self.journal.is_some() && self.health.condition().is_healthy() {
            Durability::Durable
        } else {
            Durability::Volatile
        }
    }

    fn require_running(&self) -> Result<()> {
        if self.state().is_running() {
            Ok(())
        } else {
            Err(WorkerError::SessionClosed)
        }
    }
}

/// When the authority behind bytes of input ends, on both clocks it is decided on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputAuthority {
    /// The end on the machine's continuous clock, in milliseconds since this boot.
    pub boot_ms: Option<u64>,
    /// The end in UTC milliseconds.
    pub utc_ms: Option<u64>,
}

/// What the session could not carry out itself, handed back to the caller.
///
/// Three of them belong to somebody else: a launch answer belongs to the client that asked, a
/// takeover receipt belongs to the lease that ended, and a loss that closes the creating session is
/// the runtime's to act on rather than the session's own.
#[derive(Debug, Default)]
pub struct FenceOutcome {
    /// The launch answers that became final, with the caller each belongs to.
    pub launch_answers: Vec<(
        kr_shell_integration::contract::requests::LaunchTransactionId,
        crate::fence::driver::LaunchAnswer,
    )>,
    /// The takeover receipts this stimulus completed.
    pub receipts: Vec<crate::fence::TakeoverReceipt>,
    /// The origin recorded for an accepted line.
    pub acceptance: Option<kr_protocol::root::AcceptedOrigin>,
    /// What the machine acknowledged a lease change with, when the stimulus was one.
    pub lease_acknowledged: Option<kr_shell_integration::contract::fence::LeaseAcknowledgement>,
    /// The loss that closes the creating session, when one does.
    pub close_session: Option<kr_shell_integration::contract::qualification::IntegrationLoss>,
}

/// One ordered batch of input on its way to the pseudo-terminal.
///
/// The variants are fenced differently, which is the whole reason the distinction exists. A
/// person's keystrokes belong to a lease, and a takeover discards the ones the previous holder had
/// already handed over. The host's own answer to a query the application asked belongs to the
/// application: it was asked for, nothing else can supply it, and dropping it because the lease
/// happened to move would leave the application waiting for a reply that will never come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputBatch {
    /// An attachment's input, accepted under one lease epoch.
    Lease {
        /// The epoch the lease held when these bytes were accepted.
        epoch: u64,
        /// The bytes, exactly as they arrived.
        bytes: Vec<u8>,
        /// What they do to the bracketed paste the application is inside.
        paste: PasteTransition,
        /// When the authority that accepted these bytes runs out, on the machine's own
        /// continuous clock. Null when that authority does not expire.
        ///
        /// It travels with the bytes because the writer is the last boundary before the
        /// application, and a batch can wait there: the grant behind it can end between the
        /// moment the host accepted it and the moment the terminal takes it.
        authority_deadline_boot_ms: Option<u64>,
        /// When the membership lease that accepted these bytes runs out in UTC milliseconds, for a
        /// local owner of a host that is exclusively organisation-managed. Null otherwise.
        ///
        /// Checked by the writer beside the continuous end, so a wall clock set forward ends bytes
        /// that wait for the terminal even though no request and no output frame meets the gate.
        authority_utc_deadline_ms: Option<u64>,
    },
    /// The host answering the application, on the response lane.
    Reply {
        /// The bytes of the answer.
        bytes: Vec<u8>,
        /// When the response lane stops thinking this answer worth writing, as a reading of the
        /// session's continuous clock (`boot_elapsed_ms`, the clock the writer holds), or nothing
        /// when the lane set no deadline.
        ///
        /// It travels with the bytes because the writer is the last boundary before the
        /// application, and an answer can wait there behind an application that has stopped
        /// reading its input. The lane drops an answer that has waited too long in the lane; this
        /// is the same rule for the time it waits in the queue for the terminal, and an answer the
        /// application asked for and then stopped waiting for is worse written than not.
        expires_at_ms: Option<u64>,
    },
    /// A lease has changed, with nothing queued behind it.
    ///
    /// It carries no bytes. What it carries is the moment: the writer looks at the fence when it
    /// takes a batch, and a lease that changed while nothing was queued would otherwise leave the
    /// application inside a paste until somebody typed something.
    LeaseChanged,
}

impl InputBatch {
    /// Returns how many bytes this batch is holding against the session's input budget.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Lease { bytes, .. } | Self::Reply { bytes, .. } => bytes.len(),
            Self::LeaseChanged => 0,
        }
    }

    /// Returns whether this batch carries no bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// What a batch of input does to the bracketed paste the application is inside.
///
/// The framer decides it from the delimiters the bytes complete; the *writer* keeps it, because the
/// writer is the only thing that knows what actually reached the application. A batch the writer
/// drops or abandons never happened as far as the application is concerned, however the framer read
/// it.
///
/// Where every paste delimiter these bytes carry sits inside them.
///
/// This is what the writer needs to answer two questions about a batch it delivered only part of:
/// what the application's framing is at the point where delivery stopped, and whether it stopped
/// inside a delimiter. Both need positions; neither can be answered by a summary of the batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PasteTransition {
    /// The delimiters, in the order they appear.
    pub delimiters: Vec<crate::input::Delimiter>,
}

impl PasteTransition {
    /// Returns the application's framing once `delivered` bytes of the batch have reached it.
    ///
    /// `None` means these bytes decided nothing and whatever was true before still is. A delimiter
    /// that is only partly delivered decides nothing either; the writer finishes it first, which is
    /// what makes this exact rather than a guess.
    #[must_use]
    pub fn after(&self, delivered: usize) -> Option<bool> {
        let delivered = u32::try_from(delivered).unwrap_or(u32::MAX);
        self.delimiters
            .iter()
            .rev()
            .find(|delimiter| delimiter.end <= delivered)
            .map(|delimiter| delimiter.opens)
    }

    /// Returns where a delimiter that `delivered` stopped inside of ends.
    ///
    /// A delimiter half of which reached the application is the one thing a takeover cannot leave
    /// behind: the next actor's first bytes could complete it, and its paste would begin inside the
    /// previous actor's. The writer finishes those few bytes before it abandons the rest.
    #[must_use]
    pub fn unfinished(&self, delivered: usize) -> Option<usize> {
        let delivered = u32::try_from(delivered).unwrap_or(u32::MAX);
        self.delimiters
            .iter()
            .find(|delimiter| delimiter.start() < delivered && delivered < delimiter.end)
            .map(|delimiter| delimiter.end as usize)
    }
}

/// What an attachment that never declared its terminal can offer.
///
/// Nothing that can be checked. Section 8 re-evaluates every controller when the application
/// changes its keyboard protocol; this host has nothing for that pass to change, because what it
/// checks does not depend on which protocol is in force: an attachment that cannot be put into one
/// and cannot be asked about one is refused control under every one of them, the ordinary encoding
/// included.
const UNDECLARED_TERMINAL: &str = "this attachment never declared what terminal it is, so what its keys mean cannot be \
     established";

/// What accepting input produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputAccepted {
    /// Bytes forwarded to the pseudo-terminal now.
    pub forwarded_bytes: u64,
    /// Bytes held as an incomplete delimiter prefix.
    pub held_prefix_bytes: u64,
    /// When that prefix must be forwarded even if nothing else arrives.
    pub deadline: Option<Instant>,
}

/// How much of the host's own answers may wait for an application that is not reading.
///
/// The response lane bounds what it queues; this bounds what has left the lane and is waiting for a
/// terminal whose application has stopped reading its input. An application that asks questions
/// without ever reading the answers stops being answered at this point rather than growing the
/// queue without limit. It is the response lane's share of [`MAX_QUEUED_INPUT_BYTES`], so a burst
/// of answers cannot take the whole budget and leave a person unable to type.
pub const MAX_PENDING_REPLY_BYTES: usize = 64 * 1024;

/// How many of the host's own answers may wait for an application that is not reading, as entries.
///
/// The share in bytes does not bound them as entries: answers to the common questions are a few
/// bytes each, so the share holds thousands of them, and that many entries would fill the room
/// that a person's keystrokes are counted in. It is the same fraction of [`MAX_QUEUED_INPUT_FRAMES`]
/// as the share in bytes is of [`MAX_QUEUED_INPUT_BYTES`], so a burst of answers cannot take every
/// place and leave a person unable to type.
pub const MAX_PENDING_REPLY_FRAMES: usize = MAX_QUEUED_INPUT_FRAMES / 16;

/// How much input may be waiting for the pseudo-terminal, across every producer at once.
///
/// One budget, because there is one pseudo-terminal and one application behind it. A lease holder's
/// keystrokes, the host's answers to the application's own questions and everything else that is
/// written into the terminal are counted against this together, and the writer releases each piece
/// as the application takes it. Beyond it a lease write is refused with a named result rather than
/// acknowledged, because an application that has stopped reading has not received those bytes and
/// telling the person otherwise is the one answer that is certainly wrong.
///
/// A megabyte is far more than a person can type and far more than a terminal's own buffer, so it
/// is only ever reached by an application that has genuinely stopped reading its input.
pub const MAX_QUEUED_INPUT_BYTES: usize = 1024 * 1024;

/// How many writes may be waiting for the pseudo-terminal, across every producer at once.
///
/// Bytes alone do not bound the queue: every write is an entry with a cost of its own, so a client
/// that sends one byte at a time to an application that does not read would hold about a million
/// entries inside the same megabyte. This is counted beside [`MAX_QUEUED_INPUT_BYTES`], from the
/// moment a write is accepted until the writer has given the terminal its last byte or has dropped
/// it. A write is refused, with the same named result as for bytes, when it would leave less than
/// one entry free beside its own, because the last place belongs to the prefix of a paste delimiter
/// that the recogniser may still release by itself: at most one fewer write than this waits.
pub const MAX_QUEUED_INPUT_FRAMES: usize = 4096;

/// A cursor on the output stream.
#[must_use]
pub const fn cursor(value: u64) -> StreamCursor {
    StreamCursor::new(value)
}

/// What this session's own privacy cleanup still owes, by obligation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PrivacyCleanup {
    /// A missing original record may be repaired. A disputed release
    /// requires an enabling before any retention can resume.
    unresolved: Option<UnresolvedPrivacy>,
    /// The launch or notice that an unreadable or contradictory record must account for.
    expected_off: Option<crate::privacy::PrivacyGeneration>,
    /// Why the retained output is still there, when it is.
    history: Option<String>,
    /// Why a settled receipt's content is still there, when it is.
    receipts: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum UnresolvedPrivacy {
    Unreadable(String),
    Disputed(String),
}

impl UnresolvedPrivacy {
    fn reason(&self) -> &str {
        match self {
            Self::Unreadable(why) | Self::Disputed(why) => why,
        }
    }
}

impl PrivacyCleanup {
    /// Returns the obligations of a session reopened with privacy mode on.
    ///
    /// It owes both halves: an enabling that was interrupted leaves content behind and there is
    /// nothing on disk that says whether it did.
    fn reopened_under_privacy() -> Self {
        const WHY: &str = "this session was reopened under privacy mode, so its own cleanup is \
                           run again before it is called complete";
        Self {
            unresolved: None,
            expected_off: None,
            history: Some(WHY.to_owned()),
            receipts: Some(WHY.to_owned()),
        }
    }

    /// Returns the obligations of a session that cannot say whether privacy mode is on.
    fn unresolved(why: &str) -> Self {
        Self {
            unresolved: Some(UnresolvedPrivacy::Unreadable(why.to_owned())),
            expected_off: None,
            history: Some(why.to_owned()),
            receipts: Some(why.to_owned()),
        }
    }

    /// Returns how many obligations are outstanding.
    const fn owed(&self) -> u64 {
        (self.unresolved.is_some() as u64)
            + (self.history.is_some() as u64)
            + (self.receipts.is_some() as u64)
    }

    /// Returns each obligation that is outstanding, as the subsystem it belongs to and why.
    ///
    /// Each is cleanup a store refused or a state this host could not read, so each is reported as
    /// unavailable rather than as work still settling.
    fn unavailable(&self) -> Vec<(&'static str, crate::privacy::Unavailable)> {
        [
            (
                "session",
                self.unresolved.as_ref().map(UnresolvedPrivacy::reason),
            ),
            ("history", self.history.as_deref()),
            ("receipts", self.receipts.as_deref()),
        ]
        .into_iter()
        .filter_map(|(name, why)| why.map(|why| (name, crate::privacy::Unavailable::new(why))))
        .collect()
    }

    /// Returns what is outstanding, for a person.
    fn describe(&self) -> Option<String> {
        let parts: Vec<&str> = [
            self.unresolved.as_ref().map(UnresolvedPrivacy::reason),
            self.history.as_deref(),
            self.receipts.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// A session's live agent instances, and how many announcements it has made about them.
#[derive(Debug, Default)]
struct AgentInstances {
    /// The sequence of the latest announcement.
    sequence: u64,
    /// Every instance that has not ended.
    live: BTreeMap<
        kr_protocol::ids::ApplicationInstanceId,
        kr_protocol::projection::AgentInstanceSummary,
    >,
}

/// What the latest prompt generation's resolves were answered with.
#[derive(Debug, Default)]
struct Answered {
    /// The generation the answers belong to.
    generation: Option<kr_protocol::root::PromptGeneration>,
    /// Each executable the shell named in it, with the bypass it was given or none.
    executables: Vec<(String, Option<kr_protocol::root::CommandBypassReason>)>,
}

impl Answered {
    /// The most answers one generation keeps: a line runs a bounded number of commands, and a line
    /// that runs more than this is a loop whose early answers no adoption needs.
    const RETAINED: usize = 16;

    /// Returns the answers the line of `line`'s generation was given, and none for any other line:
    /// a line that asked nothing, a pipeline for one, has no answer of an earlier line's.
    #[cfg(any(unix, test))]
    fn for_line(
        &self,
        line: Option<kr_protocol::root::PromptGeneration>,
    ) -> Vec<(String, Option<kr_protocol::root::CommandBypassReason>)> {
        if line.is_some() && line == self.generation {
            self.executables.clone()
        } else {
            Vec::new()
        }
    }

    /// Keeps one answer, forgetting the answers of an earlier generation.
    fn record(
        &mut self,
        generation: kr_protocol::root::PromptGeneration,
        executable: &str,
        bypass: Option<kr_protocol::root::CommandBypassReason>,
    ) {
        if self.generation != Some(generation) {
            self.generation = Some(generation);
            self.executables.clear();
        }
        self.executables.retain(|(held, _)| held != executable);
        if self.executables.len() == Self::RETAINED {
            self.executables.remove(0);
        }
        self.executables.push((executable.to_owned(), bypass));
    }
}

/// What an output retention pass has to say about the output it left behind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputPassReport {
    /// Why the pass left output it was asked to remove, when it did.
    pub reason: Option<String>,
    /// Whether the pass applied the age bound. One that did not, as a look at the host's cap does
    /// not and a pass on a wall clock the host cannot prove does not, cannot tell that a reason the
    /// age bound left has gone.
    pub age_applied: bool,
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kr_protocol::root::{CommandBypassReason, PromptGeneration};

    use super::{Answered, ShellExit, StartTerms, record_is_on_disk};

    /// The request that makes room for a program waits for the record that says so only up to its
    /// deadline: an answer that is read after the deadline is not taken, whatever kept the reader
    /// from reading it sooner, because the request is bounded and a program is not made after the
    /// bound. An answer that is read before it is taken, and one that says no, or none, is not.
    #[test]
    fn the_record_is_taken_only_before_its_deadline() {
        let ahead = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let answered = |answer: bool| {
            let (sender, receiver) = tokio::sync::oneshot::channel();
            sender.send(answer).expect("the receiver is held");
            receiver
        };
        assert!(
            record_is_on_disk(answered(true), ahead),
            "control: an answer read in time is taken"
        );
        assert!(
            !record_is_on_disk(answered(false), ahead),
            "a record the writer could not write is not on disk"
        );
        let (sender, receiver) = tokio::sync::oneshot::channel::<bool>();
        drop(sender);
        assert!(
            !record_is_on_disk(receiver, ahead),
            "a writer that ended without answering did not write it"
        );
        let passed = std::time::Instant::now();
        assert!(
            !record_is_on_disk(answered(true), passed),
            "an answer that is ready only after the deadline is not taken"
        );
    }

    /// A prepared session whose caller decides whether to launch a shell.
    fn session_over(journal: &std::path::Path, spool: &std::path::Path) -> super::Session {
        super::Session::open(super::SessionConfig {
            session_id: kr_protocol::ids::SessionId::new(kr_ipc::new_uuid()),
            session_epoch: kr_protocol::ids::SessionEpoch::V1,
            environment_id: kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid()),
            display_number: kr_protocol::session::DisplayNumber::new(1),
            shell: crate::testing::posix_script("sleep 120"),
            shell_mode: kr_protocol::session::ShellMode::NativeCompat,
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            launch_profile: kr_protocol::session::LaunchProfile::default(),
            worker_endpoint: None,
            desktop: kr_protocol::identity::DesktopBinding::none(),
            dimensions: kr_protocol::session::Dimensions::new(80, 24),
            journal_path: Some(journal.to_path_buf()),
            spool_directory: Some(spool.to_path_buf()),
            send_queue_bytes: 1024 * 1024,
            resident_bytes: 64 * 1024,
            time: crate::action::time::TimeSources::system(),
        })
        .expect("opens the session")
    }

    #[test]
    fn a_published_summary_cannot_keep_the_foreground_after_the_domain_closes() {
        use kr_protocol::session::{ApplicationState, SessionState};

        let directory = tempfile::tempdir().expect("session");
        let mut session = session_over(
            &directory.path().join("journal.sqlite"),
            &directory.path().join("spool"),
        );
        let domain = session.input();
        domain.lock().set_state(SessionState::Live);
        domain
            .lock()
            .put_application_state(Some(ApplicationState::AgentBusy));
        session.set_application(Some("sample-script.py".to_owned()));
        let published = session.published();
        let live = published.answer(&domain).summary;
        assert_eq!(live.application.as_deref(), Some("sample-script.py"));
        assert_eq!(live.application_state.0, Some(ApplicationState::AgentBusy));
        // Stop between the domain's transition and publication of the final summary.
        domain.lock().set_state(SessionState::Closing);
        domain.lock().set_state(SessionState::Closed);
        let closed = published.answer(&domain);
        assert_eq!(closed.summary.state, SessionState::Closed);
        assert_eq!(closed.summary.session_id, live.session_id);
        assert!(
            closed.summary.application.is_none(),
            "the closed summary disclosed a program"
        );
        assert!(
            closed.summary.application_state.0.is_none(),
            "the closed summary retained its application state"
        );
        assert!(closed.outstanding_launches.is_none());
    }

    #[test]
    fn an_inconsistent_cursor_refuses_output_before_either_stream_changes() {
        let directory = tempfile::tempdir().unwrap();
        let mut session = session_over(
            &directory.path().join("journal.sqlite"),
            &directory.path().join("spool"),
        );
        session.ingest_output(b"a").unwrap();
        // Leave a control sequence open: neither committed nor settled is the raw offset.
        session.ingest_output(b"\x1b[").unwrap();
        session.ingest_output(b"31m").unwrap();
        let cursor = session.output_cursor();
        assert_eq!(session.engine.read_offset(), cursor);
        let _ = session
            .engine
            .feed(cursor, b"x", super::InputDomain::shut_gate());
        let held = session.engine.output_cursor();
        assert!(
            session.ingest_output(b"ignored").is_err(),
            "inconsistent cursor admitted output"
        );
        assert_eq!(session.output_cursor(), cursor);
        assert_eq!(session.engine.read_offset(), cursor + 1);
        assert_eq!(session.engine.output_cursor(), held);
        assert_eq!(
            session.history_page(0, 100).unwrap().bytes.as_slice(),
            b"a\x1b[31m"
        );
        assert!(
            session.launch().is_err(),
            "an inconsistent cursor allowed a launch"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_live_cursor_failure_fences_input_and_finishes_the_stop() {
        use kr_protocol::session::{ClosureReason, SessionState};
        let directory = tempfile::tempdir().unwrap();
        let mut session = session_over(
            &directory.path().join("journal.sqlite"),
            &directory.path().join("spool"),
        );
        let release = directory.path().join("release");
        let marker = crate::testing::shell_quoted(&release);
        session.config.shell = crate::testing::posix_script(&format!(
            "n=0; while [ ! -f {marker} ] && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done; printf rejected; sleep 60"
        ));
        session.launch().expect("shell");
        let runtime = Arc::new(
            crate::runtime::SessionRuntime::start(
                session,
                Arc::new(kr_ipc::clock::SystemSharedClock),
            )
            .unwrap(),
        );
        {
            let mut held = runtime.session();
            assert_eq!(held.state(), SessionState::Live);
            let _ = held.engine.feed(0, b"x", super::InputDomain::shut_gate());
        }
        std::fs::write(release, b"go").unwrap();
        let record =
            tokio::time::timeout(std::time::Duration::from_secs(45), runtime.wait_closed())
                .await
                .expect("cursor fault did not close the session");
        assert_eq!(record.reason, ClosureReason::WorkerCrash);
        assert_eq!(runtime.state(), SessionState::Closed);
        let (again, gate) = runtime.close(ClosureReason::CloseRequested);
        assert!(!again.initiated);
        assert_eq!(again.closure, Some(record));
        gate.release();
        let session = runtime.session();
        assert_eq!(session.output_cursor(), 0);
        assert_eq!(session.engine.read_offset(), 1);
        assert_eq!(
            session.engine.output_cursor(),
            0,
            "closing sent uncommitted text"
        );
        assert!(
            session
                .history_page(0, 100)
                .unwrap()
                .bytes
                .as_slice()
                .is_empty()
        );
    }

    /// A session that closes in order while an agent's wait stands journals an `ended` row for the
    /// record, after the row of the wait, and counts no signal after the closure.
    #[test]
    fn a_session_that_closes_while_a_wait_stands_leaves_an_ended_row_for_its_record() {
        use crate::signals::{Agents, Arrival, Evidence, Look, Processes};
        use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
        use kr_protocol::signal::{
            AgentSignalChange, AgentSignalNotice, AgentSignalSetParams, AgentSignalState,
            SignalAgent,
        };

        /// Every hook's parent is the program.
        struct Under(ProcessStartIdentity);

        impl Processes for Under {
            fn parent(&self, _: &ProcessStartIdentity) -> Option<ProcessStartIdentity> {
                Some(self.0.clone())
            }

            fn is_shell(&self, _: &ProcessStartIdentity) -> bool {
                false
            }
        }

        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let journal = directory.path().join("journal.sqlite");
        let mut session = session_over(&journal, &directory.path().join("spool"));
        let agents = Arc::new(Agents::new(
            session.notices(),
            Arc::new(kr_ipc::clock::ManualSharedClock::new()),
        ));
        session.set_agents(Arc::clone(&agents));
        let program = ProcessStartIdentity::new(100, ProcessStartSource::LinuxProcStat, 1000);
        let hook = ProcessStartIdentity::new(101, ProcessStartSource::LinuxProcStat, 1010);
        let params = AgentSignalSetParams {
            session_id: session.id(),
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Blocked,
            source: kr_protocol::scalars::Digest256::from_bytes([1; 32]),
            key: kr_protocol::scalars::Nullable::some(kr_protocol::scalars::Digest256::from_bytes(
                [2; 32],
            )),
        };
        let arrival = Arrival {
            caller: &hook,
            look: Look::Program(&program),
            product: Some(SignalAgent::ClaudeCode),
            terminal: false,
        };
        assert!(agents.signal(&Under(program.clone()), arrival, &params));
        assert_eq!(
            agents.evidence(),
            Some(Evidence::Blocked),
            "the wait stands"
        );

        let _ = session.note_shell_exit(ShellExit {
            code: 0,
            signal: None,
        });

        assert!(!agents.holds_records(), "the closure ended the record");
        assert!(
            !agents.signal(&Under(program.clone()), arrival, &params),
            "a signal after the closure counts nothing"
        );
        let store = rusqlite::Connection::open(&journal).expect("the session's journal");
        let mut statement = store
            .prepare("SELECT detail FROM host_events WHERE kind = ?1 ORDER BY rowid")
            .expect("the host events are read");
        let changes: Vec<AgentSignalChange> = statement
            .query_map([crate::journal::AGENT_SIGNAL], |row| {
                row.get::<_, String>(0)
            })
            .expect("the rows are read")
            .map(|detail| {
                let detail = detail.expect("a row's detail");
                let line = detail.lines().next().expect("the row's first line");
                serde_json::from_str::<AgentSignalNotice>(line)
                    .expect("a signal row")
                    .change
            })
            .take(8)
            .collect();
        assert_eq!(
            changes,
            [AgentSignalChange::Waiting, AgentSignalChange::Ended],
            "the wait's row and then the end of its record, both before the closure"
        );
    }

    /// KR-REQ-23.45: a command that failed reads the order counter once, before its notice is
    /// queued, and the queued notice holds that reading. A journal that refuses the row leaves the
    /// notice queued with its own stamp through every write that is refused, and takes it with that
    /// stamp when it recovers, and the moment the row records is the recovery's, which is later.
    /// The row holds that stamp in both cells as written, after a replay of the feed, and from a
    /// journal opened anew once the session has closed.
    #[test]
    fn a_failed_command_is_stamped_before_it_is_queued_and_keeps_its_stamp_until_the_journal_takes_it()
     {
        use crate::testing::{
            ORDER_STAMP_BOOT_EPOCH, OrderRead, WatchedClock, order_clock, order_stamp,
        };
        use kr_protocol::attention::SessionEventNotice;

        let directory = tempfile::tempdir().expect("a directory on the internal disk");
        let journal = directory.path().join("journal.sqlite");
        let mut session = session_over(&journal, &directory.path().join("spool"));
        let queue = session.notices();
        let clock = WatchedClock::new(Some(std::sync::Arc::clone(&queue)));
        session.set_order_clock(order_clock(clock.clone()));
        let store = rusqlite::Connection::open(&journal).expect("the session's journal");
        store
            .execute_batch(
                "CREATE TRIGGER refuse_host_event BEFORE INSERT ON host_events
                 BEGIN SELECT RAISE(ABORT, 'this store refused the host event'); END;",
            )
            .expect("the store will refuse the host event");

        session.feed_command_block(kr_protocol::root::RootCommandBlockParams {
            session_id: session.id(),
            prompt_generation: PromptGeneration::new(1),
            command: "false".to_owned(),
            started_at_ms: kr_protocol::scalars::TimestampMs::new(1_700_000_000_000),
            duration_ms: kr_protocol::scalars::Nullable::null(),
            exit_status: kr_protocol::scalars::Nullable::some(kr_protocol::scalars::U64::new(3)),
            cwd: "/tmp".to_owned(),
            cwd_revision: kr_protocol::root::CwdRevision::new(1),
        });
        let decided = kr_ipc::now_ms();
        assert_eq!(
            clock.reads(),
            [OrderRead {
                reading: WatchedClock::FIRST_READING,
                queue_was_empty: Some(true),
            }],
            "the failed command reads the counter once, and before its notice is queued"
        );
        let queued = Some((
            SessionEventNotice::CommandCompleted {
                exit_status: kr_protocol::scalars::U64::new(3),
            },
            Some(order_stamp(WatchedClock::FIRST_READING)),
        ));
        assert_eq!(
            queue.front(),
            queued,
            "the queued notice holds that reading"
        );

        assert!(!session.write_session_notices(), "refused");
        assert!(!session.write_session_notices(), "refused again");
        assert_eq!(
            queue.front(),
            queued,
            "the notice the journal refused keeps the stamp of its decision"
        );
        assert_eq!(
            clock.reads().len(),
            1,
            "and no write read the counter again"
        );

        store
            .execute_batch("DROP TRIGGER refuse_host_event;")
            .expect("the store takes writes again");
        // The recovery writes at a later moment than the decision's.
        while kr_ipc::now_ms() <= decided {
            std::thread::yield_now();
        }
        assert!(session.write_session_notices(), "the store recovered");
        assert!(queue.is_empty(), "the notice the journal took is gone");
        let recorded_at: i64 = store
            .query_row("SELECT recorded_at_ms FROM host_events", [], |row| {
                row.get(0)
            })
            .expect("one row was written");
        assert!(
            u64::try_from(recorded_at).expect("a moment") > decided.get(),
            "the row records the moment of the write, which is later than the decision's"
        );
        let stored = |journal: &crate::journal::Journal| {
            journal
                .host_event_evidence(1)
                .expect("the journal reads the row")
                .map(|evidence| (evidence.boot_epoch(), evidence.boot_ms()))
        };
        // Whether the file's own cells of the row are SQL NULL, read through a connection that is
        // not the session's.
        let null_cells = |store: &rusqlite::Connection| -> (bool, bool) {
            store
                .query_row(
                    "SELECT produced_boot_epoch IS NULL, produced_boot_ms IS NULL
                     FROM host_events WHERE sequence = 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("the row is in the feed")
        };
        let expected = Some((ORDER_STAMP_BOOT_EPOCH, WatchedClock::FIRST_READING));
        // As the session's own journal reads the row, with the session still open.
        assert_eq!(
            stored(&*session.journal_mut().expect("the session has a journal")),
            expected,
            "the row holds the stamp of the decision, and not one read at the write"
        );
        // After the feed is replayed.
        let replayed = session
            .journal_mut()
            .expect("the session has a journal")
            .host_events()
            .expect("the feed replays");
        assert_eq!(replayed.len(), 1, "the feed holds the failed command once");
        assert_eq!(
            stored(&*session.journal_mut().expect("the session has a journal")),
            expected,
            "a replay of the feed leaves the stamp as it was"
        );
        assert_eq!(
            null_cells(&store),
            (false, false),
            "both cells of the row are filled in the file"
        );
        // After the writer is gone, from a journal opened anew.
        drop(session);
        let reopened = crate::journal::Journal::open_existing(&journal).expect("opens again");
        assert_eq!(
            stored(&reopened),
            expected,
            "the journal opened anew after the writer closed holds the stamp of the decision"
        );
        assert_eq!(
            null_cells(&store),
            (false, false),
            "both cells of the row are still filled after the writer closed"
        );
    }

    /// An adoption is given the bypass its own line was answered with, and none of an earlier
    /// line's: a later line that asked nothing, such as a pipeline, inherits nothing.
    #[test]
    fn a_line_is_given_only_its_own_answers() {
        let mut answered = Answered::default();
        answered.record(
            PromptGeneration::new(1),
            "/usr/local/bin/claude",
            Some(CommandBypassReason::AbsolutePath),
        );
        assert_eq!(
            answered.for_line(Some(PromptGeneration::new(1))),
            vec![(
                "/usr/local/bin/claude".to_owned(),
                Some(CommandBypassReason::AbsolutePath)
            )]
        );
        assert!(
            answered.for_line(Some(PromptGeneration::new(2))).is_empty(),
            "the next line asked nothing"
        );
        assert!(answered.for_line(None).is_empty(), "no line is running");
        answered.record(PromptGeneration::new(2), "/usr/local/bin/claude", None);
        assert_eq!(
            answered.for_line(Some(PromptGeneration::new(2))),
            vec![("/usr/local/bin/claude".to_owned(), None)],
            "a line's own answer replaces an earlier line's"
        );
    }

    /// The moment a session is held to is read after the directory is checked, so the time that
    /// check takes counts against it: a directory lookup that outlasts what is left is a start
    /// that comes too late, and the same lookup with time to spare is not.
    #[test]
    fn the_clock_is_read_after_the_directory_is_checked() {
        let command = crate::pty::ShellCommand {
            program: "/bin/sh".to_owned(),
            arguments: Vec::new(),
            cwd: "/".to_owned(),
            environment: Vec::new(),
        };
        let terms = StartTerms {
            root_is_command: true,
            not_after_boot_ms: Some(100),
            expected_start: None,
        };
        for (taken_to_the_check, admitted) in [(99, true), (100, false)] {
            let clock = std::cell::Cell::new(10_u64);
            let outcome = terms.admits(
                &command,
                |_| {
                    clock.set(taken_to_the_check);
                    true
                },
                || clock.get(),
            );
            assert_eq!(
                outcome.is_ok(),
                admitted,
                "a check that took the clock to {taken_to_the_check}"
            );
        }
    }

    /// The cursor hold, on a root editor that PowerShell runs: what the pass that ends it publishes
    /// for the answers it kept, read from the room the pump reads.
    ///
    /// Nothing serves these sessions, so the only passes are the ones a case makes, and the
    /// deadline the room holds is the one the last pass left there.
    #[cfg(not(windows))]
    mod the_hold_of_a_cursor_report {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use kr_ipc::clock::{ManualSharedClock, SharedClock};
        use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
        use kr_protocol::identity::{DesktopBinding, WorkerProfile};
        use kr_protocol::ids::{
            AttachmentId, ConnectionId, EnvironmentId, InputLeaseEpoch, RequestId, SessionEpoch,
            SessionId,
        };
        use kr_protocol::root::{
            CwdRevision, EditorBufferRevision, EditorKeymap, EditorLeaveReason, EditorState,
            KeyQueueSnapshot, PendingReaderInput, PromptGeneration, ReaderContext, ReaderRevision,
            RootEditorEnterParams, RootEditorLeaveParams,
        };
        use kr_protocol::scalars::{CanonicalSet, Nullable};
        use kr_protocol::session::{Dimensions, DisplayNumber, LaunchProfile, ShellMode};
        use kr_shell_integration::contract::events::{BridgeEvent, HooksActivated, ReaderIdle};
        use kr_shell_integration::contract::fence::LeaseView;
        use kr_shell_integration::contract::qualification::ShellKind;

        use crate::fence::FenceDriver;
        use crate::session::{Session, SessionConfig};

        /// The application asks for the device status, and the answer is the host's to give.
        const QUESTION: &[u8] = b"\x1b[5n";

        fn editor_state() -> EditorState {
            EditorState {
                buffer_empty: true,
                buffer_revision: EditorBufferRevision::new(1),
                keymap: EditorKeymap::Emacs,
                pending: PendingReaderInput::NONE,
            }
        }

        /// A managed session with a PowerShell root, on a lane clock the case moves.
        struct Prompt {
            session: Session,
            session_id: SessionId,
            clock: ManualSharedClock,
            holder: AttachmentId,
            epoch: u64,
            _host: kr_ipc::testing::TempHost,
        }

        impl Prompt {
            fn new() -> Self {
                let host = kr_ipc::testing::TempHost::create();
                let session_id = SessionId::new(kr_ipc::new_uuid());
                let clock = ManualSharedClock::new();
                let mut time = crate::action::time::TimeSources::system();
                time.continuous = Arc::new(clock.clone());
                let mut session = Session::open(SessionConfig {
                    session_id,
                    session_epoch: SessionEpoch::V1,
                    environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
                    display_number: DisplayNumber::new(1),
                    shell: crate::testing::posix_script("sleep 120"),
                    shell_mode: ShellMode::Managed,
                    worker_profile: WorkerProfile::HeadlessUser,
                    desktop: DesktopBinding::none(),
                    dimensions: Dimensions::new(80, 24),
                    journal_path: Some(host.environment().journal_database(session_id)),
                    spool_directory: Some(host.environment().session_spool(session_id)),
                    worker_endpoint: None,
                    send_queue_bytes: 8 * 1024 * 1024,
                    resident_bytes: 1024 * 1024,
                    time,
                    launch_profile: LaunchProfile::default(),
                })
                .expect("opens");
                session.launch().expect("launches");
                session.install_fence(FenceDriver::new(
                    session_id,
                    LeaseView::unheld(InputLeaseEpoch::new(0)),
                    Arc::new(kr_transport::clock::ManualClock::new()),
                ));
                {
                    let mut driver = session.fence_mut().expect("a driver");
                    assert!(driver.registered(ShellKind::PowerShell, "psreadline-2.3"));
                    let _ = driver.bridge_event(
                        RequestId::new(1),
                        &BridgeEvent::HooksActivated(HooksActivated {
                            session_id,
                            prompt_generation: PromptGeneration::new(1),
                            modules: Vec::new(),
                        }),
                    );
                }
                let mut requested = CanonicalSet::new();
                requested.insert(AttachmentCapability::ObserveTerminal);
                requested.insert(AttachmentCapability::Input);
                let params = SessionAttachParams {
                    session_id,
                    mode: AttachMode::Terminal,
                    claim_geometry: false,
                    dimensions: Nullable::some(Dimensions::new(80, 24)),
                    terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                    requested,
                };
                let holder = AttachmentId::new(kr_ipc::new_uuid());
                session
                    .attach(&params, params.requested.clone(), holder)
                    .expect("attaches");
                let epoch = session
                    .acquire_input(holder, ConnectionId::new(kr_ipc::new_uuid()), None)
                    .expect("the lease is granted")
                    .lease
                    .epoch
                    .get();
                Self {
                    session,
                    session_id,
                    clock,
                    holder,
                    epoch,
                    _host: host,
                }
            }

            fn editor_reports(&mut self, event: BridgeEvent) {
                let _ = self
                    .session
                    .stimulate_fence(|driver| driver.bridge_event(RequestId::new(2), &event))
                    .expect("a driver");
            }

            /// The root editor starts a read, and is owed the reply to its cursor question.
            fn editor_enters(&mut self) {
                self.editor_reports(BridgeEvent::EditorEnter(RootEditorEnterParams {
                    session_id: self.session_id,
                    root_process: kr_ipc::identity::current_process_start_identity()
                        .expect("this process"),
                    prompt_generation: PromptGeneration::new(1),
                    reader_revision: ReaderRevision::new(1),
                    reader_context: ReaderContext::Primary,
                    editor: editor_state(),
                    cwd_revision: CwdRevision::new(1),
                }));
            }

            /// The root editor reports itself idle, which it does once it is reading keys. It is
            /// owed no cursor report any more, and none came.
            fn editor_idles(&mut self) {
                self.editor_reports(BridgeEvent::ReaderIdle(ReaderIdle {
                    session_id: self.session_id,
                    prompt_generation: PromptGeneration::new(1),
                    reader_revision: ReaderRevision::new(1),
                    reader_context: ReaderContext::Primary,
                    snapshot: KeyQueueSnapshot::drained(),
                    editor: editor_state(),
                    cwd_revision: CwdRevision::new(1),
                }));
            }

            /// The root editor returns a line, and is owed nothing, though no cursor report came.
            fn editor_leaves(&mut self) {
                self.editor_reports(BridgeEvent::EditorLeave(RootEditorLeaveParams {
                    session_id: self.session_id,
                    prompt_generation: PromptGeneration::new(1),
                    reader_revision: ReaderRevision::new(1),
                    reason: EditorLeaveReason::CommandAccepted,
                }));
            }

            /// The deadline that the last pass left in the room for the pump to wake at.
            fn published(&self) -> Option<u64> {
                self.session.input.lock().writer().room.reply_expiry()
            }
        }

        impl Drop for Prompt {
            fn drop(&mut self) {
                let _ = self.session.force_close();
            }
        }

        /// KR-REQ-08.49: the pass that ends a cursor hold with no cursor report, while a paste is
        /// open and nothing can be written, publishes the deadline of the answer the hold kept.
        ///
        /// The hold stops an answer from ageing, and the lane has no deadline to give for it. The
        /// editor leaves while the paste is open, which frees the answer with the deadline it had,
        /// and the gate is shut, so nothing goes out. No later pass is owed, so the pass that ends
        /// the hold is the only one that can tell the pump when to look again.
        #[test]
        fn the_pass_that_ends_a_hold_behind_an_open_paste_publishes_the_answers_deadline() {
            let mut prompt = Prompt::new();
            let mut seen = Vec::new();
            prompt.editor_enters();
            prompt
                .session
                .ingest_output(b"\x1b[?2004h")
                .expect("output");
            let offered_at = prompt.clock.boot_elapsed_ms();
            prompt.session.ingest_output(QUESTION).expect("output");
            assert!(prompt.session.engine.replies_pending());
            seen.push(prompt.published());

            prompt.clock.advance(Duration::from_millis(100));
            prompt
                .session
                .write_input(
                    prompt.holder,
                    prompt.epoch,
                    0,
                    b"\x1b[200~pasted",
                    None,
                    Instant::now(),
                )
                .expect("the paste opens");
            seen.push(prompt.published());

            prompt.clock.advance(Duration::from_millis(400));
            prompt.editor_leaves();
            assert!(prompt.session.engine.replies_pending());
            assert_eq!(prompt.session.engine.replies_expired(), 0);
            seen.push(prompt.published());
            assert_eq!(
                seen,
                vec![None, None, Some(offered_at + 2_000)],
                "the hold keeps the answer from ageing, and the pass that ends it tells the pump \
                 the deadline the answer had"
            );
        }

        /// KR-REQ-08.49: the same pass, with the writer's queue full of the host's answers
        /// instead of a paste open.
        ///
        /// The share of answers is full before the editor's read begins, and nothing takes them.
        /// The answer that the hold keeps is freed with no room to go out into.
        #[test]
        fn the_pass_that_ends_a_hold_with_no_room_publishes_the_answers_deadline() {
            let mut prompt = Prompt::new();
            let mut seen = Vec::new();
            prompt
                .session
                .ingest_output(&QUESTION.repeat(256))
                .expect("output");
            // The lane's rate limit is per second: the answer after these is a second later.
            prompt.clock.advance(Duration::from_secs(1));
            prompt.editor_enters();
            let offered_at = prompt.clock.boot_elapsed_ms();
            prompt.session.ingest_output(QUESTION).expect("output");
            assert!(prompt.session.engine.replies_pending());
            seen.push(prompt.published());

            prompt.clock.advance(Duration::from_millis(500));
            prompt.editor_idles();
            assert!(
                prompt.session.engine.replies_pending(),
                "there is no room for it"
            );
            assert_eq!(prompt.session.engine.replies_expired(), 0);
            seen.push(prompt.published());
            assert_eq!(
                seen,
                vec![None, Some(offered_at + 2_000)],
                "the hold keeps the answer from ageing, and the pass that ends it tells the pump \
                 the deadline the answer had"
            );
        }
    }
}
