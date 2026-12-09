//! The environment's transfer service, hosted by the control daemon.
//!
//! The daemon owns the service's lifetime and its two endpoints; `kr-transfer` owns the store, the
//! staging area and the filesystem authority. What this module adds is the part that has to be the
//! daemon's: admission.
//!
//! * Every transfer method arrives through the daemon's ordinary path. A read is checked against
//!   current authority before and after it runs; a mutation carries an action window, is checked
//!   against the method registry, and runs on a task that a dropped connection cannot cancel part
//!   way. Nothing here has a second admission path of its own.
//! * A 1 MiB chunk does not fit a control frame, so chunks arrive on the environment's
//!   attachment-chunk endpoint: the same handshake, the same peer-credential authentication and the
//!   same action windows, framed at the attachment bound instead of the control bound. That is the
//!   local form of section 23's attachment-chunk stream; the network form is a data stream of the
//!   same kind, carrying the same frames.
//! * The service's calls are synchronous: they talk to SQLite and to files. They run on blocking
//!   tasks rather than on the daemon's reactor.
//!
//! A transfer refusal reaches the caller under the code the service decided, not a code this
//! module chose for it: `ATTACHMENT_INTEGRITY` for a chunk that does not verify, `QUOTA_EXCEEDED`
//! for a budget, `SOURCE_CHANGED` for a snapshot that cannot continue, and so on. That is why the
//! replies here are built from the protocol error rather than mapped through the daemon's own
//! failure set.
//!
//! The daemon also gives the service the two things it cannot know for itself: which sessions its
//! retention still covers, which the archive answers ([`Controller::archive_retention`]), and when
//! to sweep.
//!
//! The attachment-chunk endpoint is bound and served by whoever runs the daemon, the same way the
//! control endpoint is. That is deliberate: a listener has to be released before the next daemon
//! binds the same address, and only the owner of the task that holds it can release it at a known
//! moment. A task this module spawned and abandoned could not be.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use kr_ipc::endpoint::Listener;
use kr_protocol::envelope::{
    ControlFrame, MutationRequest, Outcome, ParamsValue, Request, Response,
};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::frame::StreamKind;
use kr_protocol::ids::{ActorId, RequestId, SessionId};
use kr_protocol::method::{Method, MethodGroup};
use kr_protocol::scalars::TimestampMs;
use kr_transfer::service::{Action, RetainedOutcome, Subject};
use kr_transfer::{Sweep, TransferService};

use crate::error::{ControllerError, Result};
use crate::given::{Given, Recorded};
use crate::service::Controller;

/// How often the daemon sweeps expired transfers.
///
/// Every window the sweep enforces is measured in hours or days, so an hour is frequent enough to
/// keep the staging area honest and rare enough that it costs nothing.
pub const SWEEP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// How many open drafts one paired device may hold.
///
/// This counts a device's drafts whose session has not ended, that no prompt has sent and whose
/// files the agent has not all taken. A draft is open until a prompt sends it to a session, its
/// target session ends, the agent has taken every file bound to it or the device ends it, and the
/// service counts it against the device's own principal. A file bound to a draft whose files the
/// agent took makes it count again, so that binding is asked the bound as a create is. The paired
/// door refuses a device's create that names no session. The page makes one draft for each session
/// it attaches files in, and another for each eight files, so the bound is several times what a
/// person works in at once; a device holds at most this many open drafts, each of up to
/// [`kr_protocol::transfer::MAX_TRANSFER_RESULT_BYTES`] of text. The person at this machine has
/// no bound and may make a draft with no session, and nothing a device sends changes the limit:
/// it is a constant of this host, which an owner cannot change.
pub const DEVICE_OPEN_DRAFTS: u64 = 64;

/// How many uploads one paired device may keep staged.
///
/// An upload is staged from `upload.begin` until it ends: while it receives chunks, while it is
/// published, and until the attachment it made expires. An attachment that a prompt has sent to a
/// session follows that session's retention instead and stops counting, as a draft a prompt has
/// sent does. A device frees a place by cancelling an upload that is still receiving, or by sending
/// a file or letting it expire, which an unused file does after seven days; a published file cannot
/// be cancelled. The bytes of every upload are bounded by the environment's own limit, so this
/// bounds what bytes do not: the rows and the files of no bytes a device leaves. The page makes a
/// draft of up to eight files and a device holds at most [`DEVICE_OPEN_DRAFTS`] drafts open, which
/// is about 512 files, so the bound leaves that much again for what is waiting to be sent. The
/// person at this machine has no bound; the limit is a constant of this host, which an owner cannot
/// change.
pub const DEVICE_STAGED_UPLOADS: u64 = 1_024;

/// What a paired device is held to by the transfer service, which the person at this machine is
/// not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeviceBounds {
    /// How many drafts the device may keep open ([`DEVICE_OPEN_DRAFTS`]).
    pub(crate) open_drafts: u64,
    /// How many uploads the device may keep staged ([`DEVICE_STAGED_UPLOADS`]).
    pub(crate) staged_uploads: u64,
}

/// What every paired device is held to, whatever its grant.
pub(crate) const PAIRED_DEVICE: DeviceBounds = DeviceBounds {
    open_drafts: DEVICE_OPEN_DRAFTS,
    staged_uploads: DEVICE_STAGED_UPLOADS,
};

/// What a transfer call answers with: the method's result, or the refusal the service decided.
pub type Answer<T> = std::result::Result<T, ProtocolError>;

/// What a caller is told when it used the wrong endpoint for a method.
pub const WRONG_ENDPOINT: &str = "this endpoint does not carry that method: attachment chunks travel on the attachment-chunk \
     endpoint and everything else on the control endpoint";

/// Returns whether one kind of stream carries a method.
///
/// The frame bound is what makes the attachment endpoint exist, and it is the only thing that
/// differs about it. Without a policy the larger bound would also admit an oversized ordinary
/// request, which the control endpoint would have refused: two endpoints with two different
/// admissions rather than one admission at two frame sizes. So each endpoint carries exactly the
/// methods its bound is for.
#[must_use]
pub fn carries(kind: StreamKind, method: Option<Method>) -> bool {
    let chunks = matches!(
        method,
        Some(Method::UploadChunk) | Some(Method::DownloadChunk)
    );
    match kind {
        StreamKind::AttachmentChunks => chunks,
        // A download's chunk stream carries the one read of a chunk and nothing else.
        StreamKind::DownloadChunks => method == Some(Method::DownloadChunk),
        _ => !chunks,
    }
}

/// What an exact repeat that arrived with no usable window is owed ([`TransferModule::settles`]).
#[derive(Debug)]
pub enum Settling {
    /// Its action claimed an effect that is not finished: the service finishes it.
    Open,
    /// Its action's claim was settled, and this is the answer it was settled with.
    Answered(Recorded<ControlFrame>),
    /// Its action claimed nothing here, so the repeat is a first admission and has no window,
    /// unless another arrival holds the action and has not reached its claim, which the door
    /// knows and this service does not.
    No,
}

/// The transfer service, as the daemon holds it.
///
/// The module owns the expiry sweep and ends it when it is dropped. It does not own the
/// attachment-chunk endpoint: that listener belongs to the caller that bound it, because releasing
/// an address is something the holder of the task has to do and a dropped module cannot.
#[derive(Debug)]
pub struct TransferModule {
    service: Arc<TransferService>,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Where this host's own tests stop a mutation that has passed the daemon's own check and not
    /// yet entered the service, so that its admission can lapse there and the service's own question
    /// is what refuses it. Compiled only with the `testing` feature.
    #[cfg(feature = "testing")]
    after_the_outer_check: Arc<crate::attention::Pause>,
    /// Where this host's own tests stop a prompt's record at its first statement, before the record
    /// reads anything, so that privacy mode can change in between. Compiled only with the
    /// `testing` feature.
    #[cfg(feature = "testing")]
    before_the_record: crate::service::ReadPause,
    /// Where this host's own tests stop a device's create or binding between its first try, which
    /// the bound refused, and its second, and how many second tries have been made. Compiled only
    /// with the `testing` feature.
    #[cfg(feature = "testing")]
    between_the_tries: Arc<crate::attention::Pause>,
    #[cfg(feature = "testing")]
    second_tries: Arc<std::sync::atomic::AtomicU64>,
    /// Where this host's own tests hold the lookup that admits a data stream, on its blocking
    /// thread. Compiled only with the `testing` feature.
    #[cfg(feature = "testing")]
    inside_the_stream_lookup: Arc<LookupHold>,
    /// The point a repeat that arrived with no usable window stops at once the claim of its action
    /// has been asked about, before it looks for the record. Compiled only with the `testing`
    /// feature.
    #[cfg(feature = "testing")]
    after_the_claim_is_asked_about: Arc<crate::attention::Pause>,
    /// The point a worker's read of a draft stops at once the transfer service has answered it,
    /// before the answer is written. Compiled only with the `testing` feature.
    #[cfg(feature = "testing")]
    after_a_read: Arc<crate::attention::Pause>,
    /// The point a worker's claim of an attachment stops at, before it enters the transfer service.
    /// Compiled only with the `testing` feature.
    #[cfg(feature = "testing")]
    before_a_claim: Arc<crate::attention::Pause>,
    /// The point a worker's claim stops at once the transfer service has decided it, before the
    /// answer is written. Compiled only with the `testing` feature.
    #[cfg(feature = "testing")]
    after_a_claim: Arc<crate::attention::Pause>,
    /// How many sweeps the daemon's own sweep loop has ended, for this crate's tests to wait for
    /// the one it makes as it starts. Compiled only into this crate's tests.
    #[cfg(test)]
    sweeps_ended: tokio::sync::watch::Sender<u64>,
}

/// The admission one transfer mutation arrived under, as the transfer service asks about it.
///
/// Every answer is the check each service asks from inside the work a mutation has begun,
/// `Controller::check_registration`: a fence this host owes and could not raise, then the
/// connection's registration under the revision the mutation was admitted at, then the accepted
/// deadline. The service asks it where the mutation begins an effect, with its own lock held, and
/// runs each commit through `Controller::under_registration`, so a withdrawal, which waits for it,
/// is ordered wholly before the check or wholly after the commit. The refusal the check gave is
/// kept, so that `TransferModule::write` can answer with it and not retain it.
pub struct TransferAdmission {
    controller: Arc<Controller>,
    carried: crate::authority::AdmittedMutation,
    /// True for an exact repeat that carries no freshness: it may finish what its action already
    /// claimed and may begin nothing.
    settling: bool,
    refusal: std::sync::Mutex<Option<ProtocolError>>,
    /// Whether the service asked this admission where it begins an effect. A draft write does so
    /// only once it has found no record of the action, as a draft whose revision an earlier attempt
    /// moved on is refused, or answered from its record, before it asks. Each upload write looks
    /// for its record under the store's lock before it first asks; `upload.finish` and
    /// `upload.cancel` let go of the lock after that look (`upload.finish` to verify the file) and
    /// ask without looking again. The second try of a create or a binding clears the mark before
    /// its call.
    reached: AtomicBool,
    /// The attachment-chunk stream the mutation arrived on, when it arrived on one. The stream's
    /// revoked state is part of what the service asks where an effect begins: the loss of the
    /// control stream, once declared, ends every chunk that has not begun its effect.
    stream: Option<Arc<crate::service::net::chunks::ChunkAdmission>>,
    // The blocking transfer owns this reference until it can no longer commit.
    _discard: Option<Arc<crate::service::net::arrivals::Arrival>>,
}

impl TransferAdmission {
    pub(crate) fn new(
        controller: Arc<Controller>,
        carried: crate::authority::AdmittedMutation,
    ) -> Arc<Self> {
        Self::control(controller, carried, None)
    }

    pub(crate) fn control(
        controller: Arc<Controller>,
        carried: crate::authority::AdmittedMutation,
        discard: Option<Arc<crate::service::net::arrivals::Arrival>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            controller,
            carried,
            settling: false,
            refusal: std::sync::Mutex::new(None),
            reached: AtomicBool::new(false),
            stream: None,
            _discard: discard,
        })
    }

    /// The admission of a chunk that arrived on `stream`.
    ///
    /// The service asks it where the chunk begins an effect, and it refuses first when the stream
    /// has been taken away: lost with its connection, or replaced by a newer stream of the same
    /// transfer. The refusal is the admission's own and is not retained, so the same chunk sent on
    /// the replacement stream is a first admission.
    pub(crate) fn on_a_stream(
        controller: Arc<Controller>,
        carried: crate::authority::AdmittedMutation,
        stream: Arc<crate::service::net::chunks::ChunkAdmission>,
    ) -> Arc<Self> {
        Arc::new(Self {
            controller,
            carried,
            settling: false,
            refusal: std::sync::Mutex::new(None),
            reached: AtomicBool::new(false),
            stream: Some(stream),
            _discard: None,
        })
    }

    /// The gate of the chunk's transfer, for the blocking call that takes the chunk into the
    /// service to hold until it ends.
    fn take_gate(&self) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        self.stream.as_ref().and_then(|stream| stream.take_gate())
    }

    /// The admission of an exact repeat that carries no freshness.
    ///
    /// The connection's registration and the fence this host owes are asked as for any mutation. A
    /// deadline is not, because the repeat began nothing: its action claimed its effect under an
    /// admission that stood then, and what is left is to finish it. Every question the service asks
    /// where an effect begins is refused, so a repeat that turned out to need a new effect writes
    /// nothing.
    pub(crate) fn settling(
        controller: Arc<Controller>,
        carried: crate::authority::AdmittedMutation,
    ) -> Arc<Self> {
        Arc::new(Self {
            controller,
            carried: crate::authority::AdmittedMutation {
                deadline: None,
                ..carried
            },
            settling: true,
            refusal: std::sync::Mutex::new(None),
            reached: AtomicBool::new(false),
            stream: None,
            _discard: None,
        })
    }

    /// The refusal of a first admission that carries no freshness.
    fn without_freshness() -> ControllerError {
        ControllerError::WindowExpired {
            detail: "this action carries no freshness, so it may finish what it has already begun \
                     and may not begin anything"
                .to_owned(),
        }
    }

    /// Asks the check, and keeps its refusal.
    fn check(&self) -> std::result::Result<(), ProtocolError> {
        if self.stream.as_ref().is_some_and(|stream| !stream.stands()) {
            return Err(self.refused(&ControllerError::PermissionDenied {
                detail: "the stream this chunk arrived on has been taken away".to_owned(),
            }));
        }
        self.controller
            .check_registration(&self.carried)
            .map_err(|error| self.refused(&error))
    }

    /// Asks the check a retained answer is owed before it goes back: a fence this host owes, and the
    /// registration under the revision the mutation was admitted at, without the deadline a receipt
    /// outlives. The refusal is not kept: a retained answer is not retained again.
    fn check_retained(&self) -> std::result::Result<(), ProtocolError> {
        self.controller
            .check_retained_under(&self.carried)
            .map_err(|error| error.to_protocol_error())
    }

    fn refused(&self, error: &ControllerError) -> ProtocolError {
        if let Some(stream) = &self.stream {
            stream.note_refusal();
        }
        let refusal = error.to_protocol_error();
        self.refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert_with(|| refusal.clone());
        refusal
    }

    /// Whether the service reached the place it begins an effect, which a service that answers an
    /// action from its own record does not.
    fn reached(&self) -> bool {
        self.reached.load(Ordering::Acquire)
    }

    /// The first refusal the check gave, when it gave one.
    fn refusal(&self) -> Option<ProtocolError> {
        self.refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl kr_transfer::service::AdmissionHook for TransferAdmission {
    fn ask(&self) -> std::result::Result<(), ProtocolError> {
        self.reached.store(true, Ordering::Release);
        if self.settling {
            return Err(self.refused(&Self::without_freshness()));
        }
        self.check()
    }

    fn run(&self, commit: &mut dyn FnMut()) -> std::result::Result<(), ProtocolError> {
        self.reached.store(true, Ordering::Release);
        if self.settling {
            return Err(self.refused(&Self::without_freshness()));
        }
        self.controller
            .under_registration(&self.carried, commit)
            .map_err(|error| self.refused(&error))
    }
}

/// Holds the lookups that admit data streams, on their blocking threads, while a suite looks at what
/// the host does meanwhile.
#[cfg(feature = "testing")]
#[derive(Debug, Default)]
struct LookupHold {
    state: std::sync::Mutex<Option<Arc<LookupHeld>>>,
}

#[cfg(feature = "testing")]
#[derive(Debug)]
struct LookupHeld {
    arrived: std::sync::mpsc::Sender<()>,
    released: std::sync::Mutex<bool>,
    changed: std::sync::Condvar,
}

#[cfg(feature = "testing")]
impl LookupHold {
    fn arm(&self) -> (std::sync::mpsc::Receiver<()>, LookupRelease) {
        let (arrived, arrival) = std::sync::mpsc::channel();
        let held = Arc::new(LookupHeld {
            arrived,
            released: std::sync::Mutex::new(false),
            changed: std::sync::Condvar::new(),
        });
        *self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&held));
        (arrival, LookupRelease(held))
    }

    /// Says a lookup has arrived and waits here until the hold is released.
    fn wait(&self) {
        let held = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let Some(held) = held else { return };
        let _ = held.arrived.send(());
        let mut released = held
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*released {
            released = held
                .changed
                .wait(released)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// The end of [`TransferModule::hold_the_stream_lookups`] that lets the held lookups go, and every
/// lookup after them. Dropping it lets them go too: a holder that fails or ends while lookups are
/// held would otherwise leave their blocking threads waiting for good, and a runtime does not shut
/// down until its blocking threads have returned.
#[cfg(feature = "testing")]
#[derive(Debug)]
pub struct LookupRelease(Arc<LookupHeld>);

#[cfg(feature = "testing")]
impl LookupRelease {
    /// Lets the lookups go.
    pub fn release(self) {
        drop(self);
    }
}

#[cfg(feature = "testing")]
impl Drop for LookupRelease {
    fn drop(&mut self) {
        *self
            .0
            .released
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.0.changed.notify_all();
    }
}

/// Where a test stops one sweep or one closure's write. A sweep stops once the archive has
/// answered which sessions retain, and before the sweep is given the answer. A closure's write
/// stops once its store call has returned, and before it lets the daemon go.
///
/// Either carries one only when a test asked for it ([`TransferModule::sweep_paused`],
/// [`TransferModule::session_ended_paused`]), so the daemon's own never stop. It exists only for
/// this crate's unit tests.
#[cfg(test)]
#[derive(Debug)]
struct StorePause {
    arrived: tokio::sync::oneshot::Sender<()>,
    go: std::sync::mpsc::Receiver<()>,
}

#[cfg(test)]
impl StorePause {
    /// Says the stopped work has arrived, and waits on its blocking thread until the test lets it go.
    fn wait(self) {
        let _ = self.arrived.send(());
        let _ = self.go.recv();
    }
}

/// What the archive answers when the sweep asks which sessions still retain what was submitted to
/// them.
///
/// The archive is read when it is asked, which is after the sweep has read the attachments, so a
/// session an attachment names was already known to this host when the archive is read.
struct ArchiveAnswers<'a> {
    owner: &'a Arc<Controller>,
    /// The stop a test asked this sweep for, taken once the archive has answered.
    #[cfg(test)]
    pause: std::sync::Mutex<Option<StorePause>>,
    /// The stop a test asked this sweep for at the clock question, taken once the sweep has read
    /// the time and before the host answers whether it can prove it.
    #[cfg(test)]
    at_the_clock: std::sync::Mutex<Option<StorePause>>,
}

impl kr_transfer::SessionRetention for ArchiveAnswers<'_> {
    fn retained(
        &self,
        sessions: &std::collections::BTreeSet<SessionId>,
    ) -> kr_transfer::Result<std::collections::BTreeSet<SessionId>> {
        let retained = self.owner.retained_among(sessions).map_err(|error| {
            kr_transfer::TransferError::RetentionUnavailable {
                detail: error.to_string(),
            }
        })?;
        #[cfg(test)]
        if let Some(pause) = self
            .pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            pause.wait();
        }
        Ok(retained)
    }

    fn clock_is_proven(&self, reading: TimestampMs) -> bool {
        #[cfg(test)]
        if let Some(pause) = self
            .at_the_clock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            pause.wait();
        }
        // The host's own reading is settled first: the floor is raised to it and written down, so
        // the check covers the reading the sweep counts its retentions from.
        self.owner.settled_now_ms();
        self.owner.lifetimes().may_forget_at(reading.get())
    }
}

impl Drop for TransferModule {
    fn drop(&mut self) {
        if let Ok(mut tasks) = self.tasks.lock() {
            for task in tasks.drain(..) {
                task.abort();
            }
        }
    }
}

/// The daemon's own wall clock, as the transfer service reads the time.
///
/// The service stamps its records and the deadlines of what it holds from this, so they are on the
/// clock the host's time contract decides about and not on one of the service's own.
///
/// Its boot counter is the host's order counter in the boot this daemon started in, and it vouches
/// for that boot only where the host's record of boots told it apart from every other when the
/// daemon started. A boot the record found spoiled is read as no boot, so the service takes every
/// row for one of another boot and ends it by its wall time alone.
#[derive(Debug)]
struct DaemonWall {
    wall: crate::service::WallClock,
    boot: crate::boots::BootClock,
    vouched: bool,
}

impl DaemonWall {
    /// Makes the clock for a daemon that started in `boot`, which the host's record of boots
    /// described as `boot_state`: only a boot it told apart from every other is vouched for.
    fn new(
        wall: crate::service::WallClock,
        boot: crate::boots::BootClock,
        boot_state: crate::attention::order::BootState,
    ) -> Self {
        Self {
            wall,
            boot,
            vouched: matches!(boot_state, crate::attention::order::BootState::Known(_)),
        }
    }
}

impl kr_transfer::Clock for DaemonWall {
    fn now_ms(&self) -> TimestampMs {
        TimestampMs::new(self.wall.now_ms())
    }

    fn boot(&self) -> Option<kr_transfer::BootReading> {
        self.vouched.then(|| kr_transfer::BootReading {
            epoch: self.boot.epoch(),
            elapsed_ms: self.boot.clock().order_elapsed_ms(),
        })
    }
}

impl TransferModule {
    /// Opens the environment's transfer service on the daemon's wall clock and the host's counter
    /// of the boot it runs in, and resolves whatever an earlier daemon left unfinished.
    ///
    /// `boot_state` is what the host's record of boots said of `boot` when the daemon started: only
    /// a boot it told apart from every other is vouched for.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the store or the staging area cannot
    /// be prepared.
    pub async fn open(
        paths: &kr_ipc::paths::EnvironmentPaths,
        wall: crate::service::WallClock,
        boot: crate::boots::BootClock,
        boot_state: crate::attention::order::BootState,
    ) -> Result<Self> {
        // Opening the store migrates it, and recovery reads whole payloads back. Both are storage
        // work, so they run on a blocking task rather than on the daemon's reactor.
        let paths = paths.clone();
        let service = tokio::task::spawn_blocking(move || {
            let clock = DaemonWall::new(wall, boot, boot_state);
            let service = TransferService::with_clock(&paths, Arc::new(clock))?;
            // A publication interrupted between its two commits is resolved before anything is
            // served, so a handle never names a file this daemon has not found.
            service.recover()?;
            Ok::<_, kr_transfer::TransferError>(service)
        })
        .await
        .map_err(|_| ControllerError::RegistryUnavailable {
            detail: "the transfer service could not be opened".to_owned(),
        })?
        .map_err(|error| ControllerError::RegistryUnavailable {
            detail: error.to_string(),
        })?;
        Ok(Self {
            service: Arc::new(service),
            tasks: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            after_the_outer_check: Arc::new(crate::attention::Pause::default()),
            #[cfg(feature = "testing")]
            before_the_record: crate::service::ReadPause::default(),
            #[cfg(feature = "testing")]
            between_the_tries: Arc::new(crate::attention::Pause::default()),
            #[cfg(feature = "testing")]
            second_tries: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            #[cfg(feature = "testing")]
            inside_the_stream_lookup: Arc::new(LookupHold::default()),
            #[cfg(feature = "testing")]
            after_the_claim_is_asked_about: Arc::new(crate::attention::Pause::default()),
            #[cfg(feature = "testing")]
            after_a_read: Arc::new(crate::attention::Pause::default()),
            #[cfg(feature = "testing")]
            before_a_claim: Arc::new(crate::attention::Pause::default()),
            #[cfg(feature = "testing")]
            after_a_claim: Arc::new(crate::attention::Pause::default()),
            #[cfg(test)]
            sweeps_ended: tokio::sync::watch::channel(0).0,
        })
    }

    /// Arms the pause a mutation, or the record of the draft a prompt names, stops at once it has
    /// passed the daemon's own check, before it enters the transfer service. Returns the end that
    /// says it has arrived, and the end that lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_after_the_outer_check(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.after_the_outer_check.arm()
    }

    /// Arms the pause a prompt's record stops at before it reads anything. Returns the end that says
    /// it has arrived, and the end that lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_the_record(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        self.before_the_record.arm()
    }

    /// Tells the transfer service how this daemon started, from the privacy reading the start
    /// restored, before any route is served.
    ///
    /// A reading whose moment the record cannot vouch for, at a generation above nought, is
    /// restart-bound: what the store of prompt markers already holds is then put behind its
    /// restart fence, for this start and every later one.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the transfer service cannot be asked.
    pub fn note_restart(&self, published: crate::privacy::Published) -> Result<()> {
        let restart_bound = published.generation.get() > 0
            && published.since_source == crate::privacy::CutoffSource::Restart;
        self.service
            .note_restart(published.generation.get(), restart_bound)
            .map_err(|error| ControllerError::RegistryUnavailable {
                detail: error.to_string(),
            })
    }

    /// Arms the pause a device's create or binding stops at between its first try, which the bound
    /// refused, and its second. It fires once; the ends are as for
    /// [`Self::pause_after_the_outer_check`].
    #[cfg(feature = "testing")]
    pub fn pause_between_the_tries(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.between_the_tries.arm()
    }

    /// How many times a device's create or binding has been tried a second time, after a refusal at
    /// the bound.
    #[cfg(feature = "testing")]
    pub fn second_tries(&self) -> u64 {
        self.second_tries.load(Ordering::Acquire)
    }

    /// Holds every lookup that admits a data stream, on its blocking thread, until the returned end
    /// releases them. Returns the end that hears each lookup arrive, one message for each, and the
    /// release. Compiled only with the `testing` feature.
    #[cfg(feature = "testing")]
    pub fn hold_the_stream_lookups(&self) -> (std::sync::mpsc::Receiver<()>, LookupRelease) {
        self.inside_the_stream_lookup.arm()
    }

    /// Looks up `actor`'s upload for a data stream's header: where it belongs, when it is receiving
    /// and has not expired.
    ///
    /// The lookup waits for the store, which a deadline cannot cancel, so it runs on a blocking task
    /// that owns `place`, the lookup place of the device's principal: the place is given back when
    /// the lookup ends, however long ago the stream that asked was given up.
    ///
    /// # Errors
    ///
    /// Returns the refusal every unknown identifier is given.
    pub(crate) async fn receiving_upload(
        &self,
        actor: ActorId,
        transfer_id: kr_protocol::ids::TransferId,
        place: tokio::sync::OwnedSemaphorePermit,
    ) -> Answer<kr_transfer::service::StoredSubject> {
        let service = Arc::clone(&self.service);
        #[cfg(feature = "testing")]
        let hold = Arc::clone(&self.inside_the_stream_lookup);
        blocking(move || {
            let _place = place;
            #[cfg(feature = "testing")]
            hold.wait();
            Ok(service.receiving_upload(&actor, transfer_id)?)
        })
        .await
    }

    /// Arms the pause a repeat that arrived with no usable window stops at once the claim of its
    /// action has been asked about, before it looks for the record. Returns the end that says it
    /// has arrived, and the end that lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_after_the_claim_is_asked_about(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.after_the_claim_is_asked_about.arm()
    }

    /// Arms the pause a worker's read of a draft stops at once the transfer service has answered
    /// it, before the answer is written. Returns the end that says it has arrived, and the end that
    /// lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_after_a_read(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.after_a_read.arm()
    }

    /// Arms the pause a worker's claim of an attachment stops at once it has been asked of this
    /// daemon, before it enters the transfer service. Returns the end that says it has arrived, and
    /// the end that lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_before_a_claim(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.before_a_claim.arm()
    }

    /// Arms the pause a worker's claim of an attachment stops at once the transfer service has
    /// decided it, whether it committed or was refused, before the answer is written. Returns the
    /// end that says it has arrived, and the end that lets it go. The pause fires once.
    #[cfg(feature = "testing")]
    pub fn pause_after_a_claim(
        &self,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<()>,
    ) {
        self.after_a_claim.arm()
    }

    /// Returns the service itself.
    #[must_use]
    pub fn service(&self) -> &Arc<TransferService> {
        &self.service
    }

    /// Queues the end of the insertions the agent of `session_id` never confirmed, because the
    /// session's worker has ended ([`TransferService::end_session_insertions`]).
    ///
    /// The write is queued on a blocking thread as it is asked for, and the answer returned here
    /// holds nothing of the daemon. While the write waits for its thread it holds the daemon
    /// weakly, so a daemon let go meanwhile goes at once, and the write, when its turn comes, does
    /// nothing: the next start ends the insertions of every closure the registry holds. Once the
    /// write runs, it holds the daemon until it is done, because the daemon's hold on its
    /// environment is what keeps a daemon started after it from opening the journal while this
    /// write still works on it.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the journal cannot be written. The
    /// sweep records every closure as ended again, so a session whose end was recorded before the
    /// write failed does not keep its insertions for good.
    pub fn session_ended(
        &self,
        daemon: &Weak<Controller>,
        session_id: SessionId,
    ) -> impl Future<Output = Result<()>> + Send + use<> {
        self.queue_session_ended(
            daemon,
            session_id,
            #[cfg(test)]
            None,
        )
    }

    /// Queues the end of a closed session's insertions as an ordinary one is, and stops it once
    /// its store work is done and before it lets the daemon go, until the test lets it go: the
    /// receiver hears it arrive there, and the sender lets it go on.
    #[cfg(test)]
    pub(crate) fn session_ended_paused(
        &self,
        daemon: &Weak<Controller>,
        session_id: SessionId,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        impl Future<Output = Result<()>> + Send + use<>,
    ) {
        let (arrived, arrival) = tokio::sync::oneshot::channel();
        let (go, going) = std::sync::mpsc::channel();
        let pause = StorePause { arrived, go: going };
        (
            arrival,
            go,
            self.queue_session_ended(daemon, session_id, Some(pause)),
        )
    }

    /// Queues the end [`TransferModule::session_ended`] describes. In this crate's unit tests it
    /// carries the pause a test asked for, if any, and stops there.
    fn queue_session_ended(
        &self,
        daemon: &Weak<Controller>,
        session_id: SessionId,
        #[cfg(test)] pause: Option<StorePause>,
    ) -> impl Future<Output = Result<()>> + Send + use<> {
        let daemon = Weak::clone(daemon);
        let service = Arc::clone(&self.service);
        let ended = tokio::task::spawn_blocking(move || {
            let Some(owner) = daemon.upgrade() else {
                return Ok(0);
            };
            let ended =
                service.end_session_insertions(&std::collections::BTreeSet::from([session_id]));
            #[cfg(test)]
            if let Some(pause) = pause {
                pause.wait();
            }
            drop(owner);
            ended
        });
        async move {
            ended
                .await
                .map_err(|_| ControllerError::RegistryUnavailable {
                    detail: "the transfer service could not end a closed session's insertions"
                        .to_owned(),
                })?
                .map(|_| ())
                .map_err(|error| ControllerError::RegistryUnavailable {
                    detail: error.to_string(),
                })
        }
    }

    /// Returns true when this daemon serves the method.
    #[must_use]
    pub fn serves(method: Method) -> bool {
        matches!(method.group(), MethodGroup::DraftsAndMedia)
    }

    /// Checks that a transfer mutation's envelope and its parameters name the same subject.
    ///
    /// A transfer names its subject in its parameters, because an action target has no transfer
    /// field: what the envelope has to agree about is the session an upload or a draft is bound to.
    /// An upload is never addressed to an application instance. A draft is made for the
    /// application its parameters name, which its target names as well, and a write of a stored
    /// draft names in its target the application the draft has, which
    /// [`TransferModule::check_subject_of_record`] compares with the stored one.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] when the two disagree.
    pub fn check_subject(method: Method, mutation: &MutationRequest) -> Result<()> {
        if mutation.target.application_instance_id.is_present()
            && !matches!(
                method,
                Method::DraftCreate
                    | Method::DraftUpdate
                    | Method::DraftDiscard
                    | Method::AgentDraftAddAttachment
            )
        {
            return Err(ControllerError::InvalidArgument(format!(
                "{} does not act on an application instance",
                method.as_str()
            )));
        }
        let (environment_id, session_id, application_instance_id) = match method {
            Method::UploadBegin => {
                let params: kr_protocol::transfer::UploadBeginParams = parse(&mutation.params)?;
                (Some(params.environment_id), params.session_id.0, None)
            }
            Method::DraftCreate => {
                let params: kr_protocol::transfer::DraftCreateParams = parse(&mutation.params)?;
                (
                    Some(params.environment_id),
                    params.session_id.0,
                    params.application_instance_id.0,
                )
            }
            // The remaining mutations name a transfer or a draft, neither of which the envelope's
            // target can carry. The environment is checked for every mutation before this point,
            // and the service checks the named subject against its own record.
            Method::UploadChunk
            | Method::UploadFinish
            | Method::UploadCancel
            | Method::DraftUpdate
            | Method::DraftDiscard
            | Method::AgentDraftAddAttachment => (None, None, None),
            _ => {
                return Err(ControllerError::InvalidArgument(format!(
                    "{} is not a transfer mutation this daemon serves",
                    method.as_str()
                )));
            }
        };
        if let Some(environment_id) = environment_id {
            if environment_id != mutation.target.environment_id {
                return Err(ControllerError::InvalidArgument(
                    "the request's target and its parameters name different environments"
                        .to_owned(),
                ));
            }
            if session_id != mutation.target.session_id.0 {
                return Err(ControllerError::InvalidArgument(
                    "the request's target and its parameters name different sessions".to_owned(),
                ));
            }
            if application_instance_id != mutation.target.application_instance_id.0 {
                return Err(ControllerError::InvalidArgument(
                    "the request's target and its parameters name different applications"
                        .to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Answers an action this service has already performed for this caller, if it has.
    ///
    /// This runs **before** the freshness window is considered, because a retry after a lost reply
    /// carries the window the action was first admitted under and this connection holds a newer
    /// one. Refusing it for that would deny a caller its own completed result, which is the one
    /// thing an action identifier exists to prevent.
    #[must_use]
    pub async fn retained(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Option<Recorded<ControlFrame>> {
        self.retained_frame(actor_id, mutation, method)
            .await
            .map(Recorded::read)
    }

    /// The frame the record gives, before it is marked as read from a record.
    async fn retained_frame(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Option<ControlFrame> {
        let digest = kr_protocol::digest::mutation_digest(mutation, actor_id).ok()?;
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let action_id = mutation.action_id.get();
        let name = method.as_str();
        let outcome = blocking(move || kept(&service, &actor, action_id, name, digest)).await;
        match outcome {
            // The blocking task itself failed, which says nothing about the action.
            Err(error) => Some(frame(mutation.request_id, Err(error))),
            Ok(None) => None,
            Ok(Some(retained)) => Some(frame(mutation.request_id, answer_of(retained))),
        }
    }

    /// Says what an exact repeat of a transfer action that arrived with no usable window is owed.
    ///
    /// A publication and a cancellation are two commits with a claim recorded by the first. A
    /// repeat of such an action finishes what the claim began, which is no first admission and
    /// needs no deadline of its own: a repeat is the original request, window included, and on a
    /// replacement connection that window is one this connection never issued. What the caller is
    /// owed is the effect, not a refusal about a window the action was admitted under.
    ///
    /// A claim moves from open to settled and never back, so a claim that is no longer open is read
    /// once more for the answer it was settled with.
    pub async fn settles(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Settling {
        let Ok(digest) = kr_protocol::digest::mutation_digest(mutation, actor_id) else {
            return Settling::No;
        };
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let action_id = mutation.action_id.get();
        let name = method.as_str();
        #[cfg(feature = "testing")]
        let after_the_claim_is_asked_about = Arc::clone(&self.after_the_claim_is_asked_about);
        let open = blocking(move || {
            let open = service.claim_is_open(&actor, action_id, name, digest);
            #[cfg(feature = "testing")]
            after_the_claim_is_asked_about.wait();
            open.map_err(|error| {
                ControllerError::found_unreadable_on_the_wire(error.into(), RECORDS)
            })
        })
        .await;
        match open {
            Ok(true) => return Settling::Open,
            Ok(false) => {}
            // A claim that cannot be read is not one that is not open: the second look for the
            // record gives nothing for an open claim, and the repeat would be refused for its
            // window, which says nothing was done.
            Err(error) => {
                return Settling::Answered(Recorded::read(frame(mutation.request_id, Err(error))));
            }
        }
        match self.retained(actor_id, mutation, method).await {
            Some(answer) => Settling::Answered(answer),
            None => Settling::No,
        }
    }

    /// Writes the end of each session the registry holds as closed among the sessions the drafts
    /// `actor_id` holds open target and `target`, the one the write names, before a create or a
    /// binding is counted against those drafts.
    ///
    /// A session's closure queues the write that ends its drafts on a task of its own, so a create
    /// or a binding that follows closely, or a write that failed and waits for the next sweep or
    /// start, would count drafts of a session that has ended, or add one for it. Each create and
    /// each binding settles, before its count, the closed sessions its principal's open drafts
    /// target and the one it names, whatever the count is: a draft of a session recorded closed
    /// before then stops counting without a second try, and a create that names one is refused as
    /// the service refuses any draft for an ended session, unless the bound speaks first. A create's
    /// or a binding's refusal at the bound is kept only after a second settle and a second count
    /// ([`Self::write`]). What remains possible is a refusal for a draft whose session another
    /// create's own registry read missed and then closed, at the first settle and again at the
    /// second, or one after a settle that failed in both passes. The registry is read once for each
    /// session in a pass: each distinct session that the principal's drafts target that no prompt
    /// has sent and that are not orphaned, spent drafts among them, and the write's own session.
    /// That is at most one more than the number of those sessions, under the registry's lock, and
    /// the bound does not limit it, because a spent draft does not count against the bound. A
    /// create or a binding at the bound makes two passes, each of which reads the sessions as the
    /// drafts then stand, so up to twice that many key reads and two scans of the drafts, besides
    /// the store's other reads and writes, which are as they are for any such write. A pass that
    /// cannot be made leaves a line in the log and does not stop the write: the service counts
    /// what it holds.
    pub(crate) async fn settle_closures_of_open_drafts(
        &self,
        owner: &Arc<Controller>,
        actor_id: &ActorId,
        target: Option<SessionId>,
    ) {
        let service = Arc::clone(&self.service);
        let owner = Arc::clone(owner);
        let actor = actor_id.clone();
        let settled = tokio::task::spawn_blocking(move || {
            settle_closures(&owner, &service, &actor, target);
        })
        .await;
        if settled.is_err() {
            say_closures_unsettled();
        }
    }

    /// Records that a prompt sends a draft to a session, which moves the draft's attachments, and
    /// any it gets later, from the seven-day window of an unused attachment onto that session's
    /// retention.
    ///
    /// It runs before the prompt is forwarded to the session's worker, so that nothing the worker
    /// does or fails to do afterwards decides whether a file this host was asked to hand to a
    /// session is kept. A draft is sent to one session, so a repeat of the prompt adds nothing to the
    /// journal. The actor must hold the draft at the revision confirmed for this prompt.
    ///
    /// The record is a write, so it is made under the admission the prompt arrived under, asked
    /// where the service takes its own lock and again around the commit: a prompt whose deadline
    /// passed or whose registration was withdrawn while it waited records nothing.
    ///
    /// # Errors
    ///
    /// The service refuses an unknown draft, a changed draft, a draft that belongs to another
    /// session, a draft with a file that belongs to another session, a
    /// draft written for another application, or under another binding revision of it, than the
    /// prompt's (`DRAFT_CONFLICT`), a session that
    /// has ended (`SESSION_CLOSED`), and an admission that no longer stands.
    pub(crate) async fn record_submission(
        &self,
        actor_id: &ActorId,
        prompted: PromptedDraft,
        expected_revision: kr_protocol::ids::DraftRevision,
        session_id: SessionId,
        privacy_generation: u64,
        admission: Arc<TransferAdmission>,
    ) -> Answer<usize> {
        #[cfg(feature = "testing")]
        self.before_the_record.wait().await;
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let admission = kr_transfer::service::Admission::new(admission);
        #[cfg(feature = "testing")]
        let after_the_outer_check = Arc::clone(&self.after_the_outer_check);
        blocking(move || {
            #[cfg(feature = "testing")]
            after_the_outer_check.wait();
            match service.record_prompt(
                &actor,
                prompted.draft_id,
                expected_revision,
                session_id,
                prompted.application_instance_id,
                prompted.binding_revision,
                privacy_generation,
                &admission,
            ) {
                Err(kr_transfer::TransferError::UnknownDraft { .. }) => Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "the draft is unavailable",
                )),
                other => Ok(other?),
            }
        })
        .await
    }

    /// Answers one question a session's worker asks about a draft, on a blocking task that a dropped
    /// connection cannot cancel part way: what it holds, what the prompt that sent it submits (its
    /// text with what it holds), a claim of one binding for an offer to the agent or for that
    /// submission, or the report of the offer.
    ///
    /// A refusal is the answer the service decided, under its code, and its retry category tells
    /// the worker whether asking again can help.
    pub(crate) async fn draft_step(
        &self,
        session_id: SessionId,
        actor_id: ActorId,
        step: kr_protocol::insertion::DraftStep,
        privacy: crate::privacy::PrivacyState,
    ) -> kr_protocol::insertion::DraftAnswer {
        use kr_protocol::insertion::{DraftAnswer, DraftStep};
        use kr_protocol::paste::PasteReason;
        let service = Arc::clone(&self.service);
        #[cfg(feature = "testing")]
        let after_a_read = Arc::clone(&self.after_a_read);
        #[cfg(feature = "testing")]
        let before_a_claim = Arc::clone(&self.before_a_claim);
        #[cfg(feature = "testing")]
        let after_a_claim = Arc::clone(&self.after_a_claim);
        let reporting_paste = matches!(&step, DraftStep::PasteReport(_));
        blocking(move || {
            Ok(match step {
                DraftStep::Facts { draft_id } => {
                    let read = service.insertion_facts(&actor_id, session_id, draft_id);
                    #[cfg(feature = "testing")]
                    after_a_read.wait();
                    DraftAnswer::Facts(read?)
                }
                DraftStep::Submission { draft_id } => DraftAnswer::Submission(Box::new(
                    service.insertion_submission(&actor_id, session_id, draft_id)?,
                )),
                DraftStep::Begin(begin) => {
                    #[cfg(feature = "testing")]
                    before_a_claim.wait();
                    let decided = service.insertion_begin(
                        &actor_id,
                        session_id,
                        &begin,
                        &kr_ipc::clock::SystemSharedClock,
                    );
                    #[cfg(feature = "testing")]
                    after_a_claim.wait();
                    DraftAnswer::Claim(Box::new(decided?))
                }
                DraftStep::Report(report) => DraftAnswer::Reported(
                    service.record_insertion_outcome(&actor_id, session_id, &report)?,
                ),
                // A paste is claimed only for a product the host has measured: the table decides
                // before the claim is looked at, and the shipped table is empty.
                DraftStep::PasteBegin(begin) => {
                    if !PASTE_MEASURED.contains(&begin.product) {
                        return Err(ProtocolError::new(
                            PasteReason::ProgramInFront.code(),
                            PasteReason::ProgramInFront.words(),
                        ));
                    }
                    DraftAnswer::PasteClaim(Box::new(service.paste_begin(
                        &actor_id,
                        session_id,
                        &begin,
                        &kr_ipc::clock::SystemSharedClock,
                    )?))
                }
                // The report of a paste that was claimed is taken whatever the table says now, so
                // a claim made before an update is settled after it. A paste settled while privacy
                // mode is on keeps no content.
                DraftStep::PasteReport(report) => {
                    let withheld = privacy.now().private;
                    match service.paste_report(&actor_id, session_id, &report, withheld) {
                        // The journal knows this action settled but kept no result. A repeat
                        // cannot recover it, so return the refusal as a completed exchange.
                        Err(
                            error @ kr_transfer::TransferError::Retained {
                                code: ErrorCode::OutcomeUnknown,
                                ..
                            },
                        ) => DraftAnswer::Refused(error.into()),
                        result => DraftAnswer::PasteReported(result?),
                    }
                }
            })
        })
        .await
        .unwrap_or_else(|error| DraftAnswer::Refused(draft_failure(reporting_paste, error)))
    }

    /// Notes every session this host knows as one whose agent may be sent a prompt that names a
    /// draft without this host being told, the first time a daemon of this build starts over a
    /// transfer journal an earlier build wrote, and notes nothing at any start after.
    ///
    /// A worker that outlived the daemon before this one is of an earlier build, and one of a build
    /// before the control daemon recorded the draft a prompt names takes such a prompt on its own
    /// socket, where this host is not told ([`kr_transfer::TransferService::note_unseen_prompt_sessions`]).
    /// At the first start of this build over such a journal every session this host knows was started
    /// by a daemon of an earlier build, and a session started by this build's daemon afterwards has a
    /// worker that refuses a draft prompt that does not come from the daemon, so noting is done once.
    /// A journal this build makes has no earlier session to note.
    ///
    /// The sessions are the registry's, in every launch phase, and the archive's: a worker that has
    /// not yet reported, one that has stopped answering and one that has ended are among them. A
    /// start that cannot note them does not go on, because no sweep may run before the host has.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::RegistryUnavailable`] when the registry, the archive or the
    /// journal cannot be read or written.
    pub(crate) async fn note_sessions_of_earlier_builds(
        &self,
        owner: &Arc<Controller>,
    ) -> Result<()> {
        let service = Arc::clone(&self.service);
        let owner = Arc::clone(owner);
        let unavailable = |detail: String| ControllerError::RegistryUnavailable { detail };
        tokio::task::spawn_blocking(move || -> Result<()> {
            let storage = |error: kr_transfer::TransferError| unavailable(error.to_string());
            if service.noting().map_err(storage)? != kr_transfer::Noting::Owed {
                return Ok(());
            }
            let known = owner.archive_retention()?.sessions();
            service.note_unseen_prompt_sessions(&known).map_err(storage)
        })
        .await
        .map_err(|_| unavailable("the sessions of earlier builds could not be noted".to_owned()))?
    }

    /// Resolve a stored read under the caller's principal before choosing a grant.
    pub(crate) async fn stored_session(
        &self,
        actor_id: &ActorId,
        request: &Request,
    ) -> Answer<Option<SessionId>> {
        let subject = match request.method.method() {
            Some(Method::UploadStatus) => {
                let params: kr_protocol::transfer::UploadStatusParams = typed(&request.params)?;
                Subject::Transfer(params.transfer_id)
            }
            Some(Method::DraftRead) => {
                let params: kr_protocol::transfer::DraftReadParams = typed(&request.params)?;
                Subject::Draft(params.draft_id)
            }
            _ => {
                return Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    "no stored transfer subject",
                ));
            }
        };
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        blocking(move || Ok(service.stored_subject(&actor, subject)?.session_id)).await
    }

    /// Only the paired door can check the route and its live execution.
    pub(crate) async fn review_after_discard(
        &self,
        actor: &ActorId,
        request: RequestId,
        draft: kr_protocol::ids::DraftId,
        action: kr_protocol::ids::ActionId,
    ) -> ControlFrame {
        let service = Arc::clone(&self.service);
        let actor = actor.clone();
        let answer = blocking(move || {
            let Some(snapshot) = service.draft_read_after_discard(&actor, draft, action)? else {
                return Err(ProtocolError::new(
                    ErrorCode::OutcomeUnknown,
                    "the discard requires its original answer",
                ));
            };
            encode(&snapshot)
        })
        .await;
        frame(request, answer)
    }

    /// Serves one transfer read and returns the frame it answers with.
    #[must_use]
    pub async fn read_frame(&self, actor_id: &ActorId, request: &Request) -> ControlFrame {
        frame(request.request_id, self.read(actor_id, request).await)
    }

    /// Serves one transfer mutation and returns the frame it answers with, and whether the service
    /// read it from the record of an earlier submission of the action.
    ///
    /// `admission` and `device` are as [`Self::write`].
    pub(crate) async fn write_frame(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        admission: Arc<TransferAdmission>,
        device: Option<DeviceBounds>,
    ) -> Given<ControlFrame> {
        self.write(actor_id, mutation, method, admission, device)
            .await
            .map(|answer| frame(mutation.request_id, answer))
    }

    /// Checks that a mutation's envelope names the subject its stored object belongs to.
    ///
    /// An action target cannot carry a transfer, so the parameters name the transfer or the draft
    /// and the envelope names the session. Neither proves the other, which leaves a request able to
    /// address session A while acting on an object that belongs to session B: the receipt would
    /// name a session the effect never touched. Ownership does not catch it, because both are the
    /// same principal's. The stored subject is the authority, and this is where the two are
    /// compared.
    /// This is a read, and it waits: for a blocking thread and for the journal's lock. So the
    /// caller runs it *before* the admission check, and the admission check is the last thing
    /// between a mutation and its effect.
    pub async fn check_subject_of_record(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
    ) -> Answer<Option<Recorded<ProtocolError>>> {
        let Some(subject) = subject_of(&mutation.params, method)? else {
            // `upload.begin` and `draft.create` allocate their subject, so there is nothing stored
            // to compare with; `check_subject` compares their parameters instead.
            return Ok(None);
        };
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let stored = blocking(move || {
            Ok(match service.stored_subject(&actor, subject) {
                Ok(stored) => Ok(Some(stored)),
                // A draft that is gone is not refused here: a draft can be ended while a copy of
                // an action that wrote it is on its way, and the service answers an action it
                // performed from its record, and refuses any other as unknown in the words it
                // uses for every draft the caller does not hold.
                Err(kr_transfer::TransferError::UnknownDraft { .. })
                    if matches!(subject, Subject::Draft(_)) =>
                {
                    Ok(None)
                }
                Err(error) => Err(ProtocolError::from(error)),
            })
        })
        .await?;
        // A stored subject that cannot be read says that a record exists.
        let stored = match stored {
            Ok(stored) => stored,
            Err(unreadable) => return Ok(Some(Recorded::read(unreadable))),
        };
        let Some(stored) = stored else {
            return Ok(None);
        };
        if stored.environment_id != mutation.target.environment_id {
            return Ok(Some(Recorded::read(ProtocolError::new(
                ErrorCode::EnvironmentUnavailable,
                "this object belongs to another environment",
            ))));
        }
        // An object bound to a session is acted on by a request that names that session. A
        // target that names none would otherwise produce a receipt against the environment for an
        // effect on a session, and one that names another session would name the wrong one.
        if stored.session_id.is_some() && mutation.target.session_id.0 != stored.session_id {
            return Ok(Some(Recorded::read(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "this object belongs to a session, and the request's target does not name it",
            ))));
        }
        if mutation.target.session_id.0.is_some()
            && mutation.target.session_id.0 != stored.session_id
        {
            return Ok(Some(Recorded::read(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "the request's target and the object it acts on name different sessions",
            ))));
        }
        // The application is held as the session is: a draft made for one is written by a request
        // whose target names it, and a draft made for none by a request that names none. A target
        // can name an application only inside a session, which the grant and the connection's
        // scope were decided for, so naming one reaches nothing the session's own check did not.
        if stored.application_instance_id.is_some()
            && mutation.target.application_instance_id.0 != stored.application_instance_id
        {
            return Ok(Some(Recorded::read(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "this object belongs to an application, and the request's target does not name it",
            ))));
        }
        if mutation.target.application_instance_id.0.is_some()
            && mutation.target.application_instance_id.0 != stored.application_instance_id
        {
            return Ok(Some(Recorded::read(ProtocolError::new(
                ErrorCode::InvalidArgument,
                "the request's target and the object it acts on name different applications",
            ))));
        }
        Ok(None)
    }

    /// Serves one transfer read.
    ///
    /// # Errors
    ///
    /// Returns the refusal the service decided, under the service's own code.
    pub async fn read(&self, actor_id: &ActorId, request: &Request) -> Answer<ParamsValue> {
        let Some(method) = request.method.method() else {
            return Err(ProtocolError::new(
                ErrorCode::PermissionDenied,
                "the method is not in the registry",
            ));
        };
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let params = request.params.clone();
        blocking(move || match method {
            Method::UploadStatus => encode(&service.upload_status(&actor, &typed(&params)?)?),
            Method::DraftRead => {
                let request: kr_protocol::transfer::DraftReadParams = typed(&params)?;
                if request.after_discard.is_some() {
                    return Err(clear_unsupported());
                }
                encode(&service.draft_read(&actor, &request)?)
            }
            Method::DownloadBegin => encode(&service.download_begin(&actor, &typed(&params)?)?),
            Method::DownloadChunk => encode(&service.download_chunk(&actor, &typed(&params)?)?),
            _ => Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "{} is not a transfer read this daemon serves",
                    method.as_str()
                ),
            )),
        })
        .await
    }

    /// Serves one page of `session.images` for `session_id`: the images the prompts of the session
    /// carried, as the transfer service lists them under `carried`, within the result bound.
    ///
    /// The privacy generation and the moment the list is held to come from the door, which took
    /// them before it read anything, and the page is made from one read of the service's stores.
    ///
    /// # Errors
    ///
    /// Returns the refusal the service decided, under the service's own code.
    pub(crate) async fn session_images(
        &self,
        session_id: SessionId,
        carried: kr_transfer::prompt_markers::Carried,
        after: Option<kr_protocol::transfer::SessionImagesCursor>,
    ) -> Answer<ParamsValue> {
        let service = Arc::clone(&self.service);
        blocking(move || {
            encode(&service.session_images(
                service.environment_id(),
                session_id,
                carried,
                after.as_ref(),
                kr_protocol::transfer::MAX_TRANSFER_RESULT_BYTES,
            )?)
        })
        .await
    }

    /// Serves one transfer mutation, answering an exact repeat from its retained record.
    ///
    /// The de-duplication key is the actor and the action together, and the payload digest decides
    /// whether a repeat is the same action or a reused identifier. That is what makes a lost reply
    /// to `upload.finish` resolvable without publishing a second file, and what makes a repeated
    /// chunk or cancellation cost nothing.
    ///
    /// `admission` is the daemon's answer to whether the admission the mutation was accepted under
    /// still stands. It is asked inside the blocking work, once no retained record has answered
    /// and immediately before the action, the way the project service asks it; and the service asks
    /// it again, inside its own lock, at each place the mutation begins an effect and around each
    /// commit that makes one durable ([`TransferAdmission`]).
    ///
    /// `device` is what a paired device is held to and shown: how many drafts it may keep open and
    /// how many uploads it may keep staged, and the bytes its own principal has staged where the
    /// environment's total is shown to anyone else. `None` is the person at this machine, whose
    /// drafts and uploads have no bound. A create asks the open-drafts bound, and so does a binding
    /// that brings a draft the agent has taken every file of back into the count. The bound's
    /// refusal of either is kept as the action's outcome only after the closed sessions are settled
    /// once more and the call is made once more ([`tried_again_at_the_bound`]).
    ///
    /// The answer says whether the service read it from the record of an earlier submission of the
    /// action. A copy goes back only under the authority this attempt arrived under, asked once the
    /// copy is in hand ([`Given::checked`]): the check's refusal replaces the copy, and is given as
    /// a copy that was withheld. The conflict of a reused identifier is no copy and is held to the
    /// same check.
    ///
    /// # Errors
    ///
    /// Returns the refusal the service decided, under the service's own code, or the admission's
    /// refusal.
    pub(crate) async fn write(
        &self,
        actor_id: &ActorId,
        mutation: &MutationRequest,
        method: Method,
        admission: Arc<TransferAdmission>,
        device: Option<DeviceBounds>,
    ) -> Given<Answer<ParamsValue>> {
        let digest = match kr_protocol::digest::mutation_digest(mutation, actor_id) {
            Ok(digest) => digest,
            Err(error) => {
                return Given::fresh(Err(ProtocolError::new(
                    ErrorCode::InvalidArgument,
                    error.to_string(),
                )));
            }
        };
        let copied = Arc::new(AtomicBool::new(false));
        let found = Arc::clone(&copied);
        let standing = Arc::clone(&admission);
        let service = Arc::clone(&self.service);
        let actor = actor_id.clone();
        let params = mutation.params.clone();
        // What a binding asks of the installed integrations: a typed submission is bound only for
        // a contribution one of them declared. The admissions are computed here, where this task
        // may wait on the catalogue, for every typed bind that reaches this point, and the
        // packages are read inside the blocking work, after the retained look-up, so a binding
        // that has its record never waits on the package read.
        let asked = (method == Method::AgentDraftAddAttachment)
            .then(|| typed::<kr_protocol::transfer::AgentDraftAddAttachmentParams>(&params).ok())
            .flatten()
            .map(|params| params.contribution);
        let snapshot = match &asked {
            Some(contribution)
                if contribution.insertion_method
                    == kr_protocol::transfer::InsertionMethod::TypedSubmission =>
            {
                admission
                    .controller
                    .current_snapshot(tokio::time::Instant::now())
                    .await
            }
            _ => None,
        };
        let integrations = Arc::clone(admission.controller.integrations());
        let action_id = mutation.action_id.get();
        let name = method.as_str();
        #[cfg(feature = "testing")]
        let after_the_outer_check = Arc::clone(&self.after_the_outer_check);
        #[cfg(feature = "testing")]
        let between_the_tries = Arc::clone(&self.between_the_tries);
        #[cfg(feature = "testing")]
        let second_tries = Arc::clone(&self.second_tries);
        // The session the door settled for this write: the one the request's target names.
        let target_session = mutation.target.session_id.0;
        // The binding revision the request was made under, which a draft that names an
        // application keeps: the envelope states it exactly when it names the application.
        let target_binding_revision = mutation.target.agent_binding_revision.0;
        let answer = blocking(move || {
            // The transfer's gate is held by this call until it ends, and not by the stream's task,
            // which is aborted when its connection ends while this call goes on.
            let _gate = admission.take_gate();
            // A look at the record that cannot read it says a record exists, so what it answers is
            // a copy whichever way it is told. The other places this work cannot read or write a
            // record answer the word that the outcome is unknown, which carries no record, except
            // a refusal the request alone decided, which is told as itself, the conflict of a
            // reused identifier, and a store the service itself could not read, which is told as
            // the service refused it. None of them carries another attempt's record.
            let looked_at = || {
                let looked = kept(&service, &actor, action_id, name, digest);
                if looked
                    .as_ref()
                    .is_err_and(|error| error.code == ErrorCode::OutcomeUnknown)
                {
                    found.store(true, Ordering::Release);
                }
                looked
            };
            if let Some(retained) = looked_at()? {
                // Found here, after the lookup the door made before it considered a first
                // admission: another attempt may have recorded it since.
                found.store(true, Ordering::Release);
                return answer_of(retained);
            }
            // Nothing retained, so this is a first admission and it is about to act. The admission
            // is asked here rather than before the blocking task started: the task had to be
            // scheduled and the journal read, both of which wait, and a first admission may not
            // begin while this host owes a fence it could not raise, under a registration it has
            // withdrawn or replaced, or after its deadline. The refusal is not retained, so the
            // same action submitted again under a window that still stands is decided again. A
            // retry of a completed action never reaches this, because the record above answered
            // it. The service asks again inside its own lock and around each commit, because
            // taking the lock and opening the transaction wait as well.
            // An exact repeat that carries no freshness is only ever allowed to finish an effect
            // its action already claimed, which is the one thing a lapsed window does not take
            // from it. Anything else it asks for is a first admission, and has none.
            if admission.settling
                && !service
                    .claim_is_open(&actor, action_id, name, digest)
                    .map_err(|error| {
                        ControllerError::found_unreadable_on_the_wire(error.into(), RECORDS)
                    })?
            {
                // A claim moves from open to settled and never back, so one that is not open
                // now and was when the lookup above found it open has been settled since, and
                // what it was settled with is the answer.
                if let Some(retained) = looked_at()? {
                    found.store(true, Ordering::Release);
                    return answer_of(retained);
                }
                return Err(admission.refused(&TransferAdmission::without_freshness()));
            }
            admission.check()?;
            #[cfg(feature = "testing")]
            after_the_outer_check.wait();
            // Whether an installed integration declared the path this binding asks for. A
            // declaration that cannot be read is not known, which is a refusal of this attempt
            // alone and is not retained: the same action asked again once the packages can be
            // read is decided then.
            let declared = match &asked {
                Some(contribution) => {
                    declaration_stands(contribution, snapshot.as_ref(), &integrations)?
                }
                None => true,
            };
            // The action this mutation is performed under. The draft methods, whose idempotency is
            // their own identifier, commit it beside the state they change, which is what makes a
            // crash between the mutation and its record impossible.
            let performed = Action {
                actor_id: actor.clone(),
                action_id,
                method: name.to_owned(),
                payload_digest: digest,
                admission: kr_transfer::service::Admission::new(admission.clone()),
            };
            // Whether the service's refusal was decided by the request alone, which no copy of the
            // request can have changed ([`kr_transfer::TransferError::is_decided_by_the_request`]).
            let by_the_request = std::cell::Cell::new(false);
            let told = |error: kr_transfer::TransferError| {
                by_the_request.set(error.is_decided_by_the_request());
                ProtocolError::from(error)
            };
            // What a second try of a create or a binding does first, for the host's own tests.
            let at_the_second_try = || {
                #[cfg(feature = "testing")]
                {
                    second_tries.fetch_add(1, Ordering::AcqRel);
                    between_the_tries.wait();
                }
            };
            // Every arm runs inside a closure, so a refusal the service decided reaches the
            // retention below instead of returning from the task. An action whose failure was not
            // retained could be performed again under the same identifier and succeed.
            let outcome = (|| -> Answer<ParamsValue> {
                match method {
                    Method::UploadBegin => encode(
                        &service
                            .upload_begin(
                                &actor,
                                &typed(&params)?,
                                Some(&performed),
                                device.map(|bounds| kr_transfer::service::DeviceView {
                                    staged_upload_limit: bounds.staged_uploads,
                                }),
                            )
                            .map_err(&told)?,
                    ),
                    Method::UploadChunk => encode(
                        &service
                            .upload_chunk(&actor, &typed(&params)?, Some(&performed))
                            .map_err(&told)?,
                    ),
                    Method::UploadFinish => encode(
                        &service
                            .upload_finish(&actor, &typed(&params)?, Some(&performed))
                            .map_err(&told)?,
                    ),
                    Method::UploadCancel => encode(
                        &service
                            .upload_cancel(&actor, &typed(&params)?, Some(&performed))
                            .map_err(&told)?,
                    ),
                    Method::DraftCreate => {
                        let params: kr_protocol::transfer::DraftCreateParams = typed(&params)?;
                        let draft_limit = device.map(|bounds| bounds.open_drafts);
                        let create = || {
                            service.draft_create(
                                &actor,
                                &params,
                                target_binding_revision,
                                Some(&performed),
                                draft_limit,
                            )
                        };
                        let made = tried_again_at_the_bound(
                            create(),
                            draft_limit,
                            &admission,
                            &service,
                            &actor,
                            params.session_id.0,
                            || {
                                at_the_second_try();
                                create()
                            },
                        );
                        encode(&made.map_err(&told)?)
                    }
                    Method::DraftUpdate => encode(
                        &service
                            .draft_update(&actor, &typed(&params)?, Some(&performed))
                            .map_err(&told)?,
                    ),
                    Method::DraftDiscard => encode(
                        &service
                            .draft_discard(&actor, &typed(&params)?, Some(&performed))
                            .map_err(&told)?,
                    ),
                    Method::AgentDraftAddAttachment => {
                        let params: kr_protocol::transfer::AgentDraftAddAttachmentParams =
                            typed(&params)?;
                        if !declared {
                            return Err(undeclared_path(params.contribution.insertion_method));
                        }
                        let draft_limit = device.map(|bounds| bounds.open_drafts);
                        let bind = || {
                            service.draft_add_attachment(
                                &actor,
                                &params,
                                Some(&performed),
                                draft_limit,
                            )
                        };
                        let bound = tried_again_at_the_bound(
                            bind(),
                            draft_limit,
                            &admission,
                            &service,
                            &actor,
                            target_session,
                            || {
                                at_the_second_try();
                                bind()
                            },
                        );
                        encode(&bound.map_err(&told)?)
                    }
                    _ => Err(ProtocolError::new(
                        ErrorCode::InvalidArgument,
                        format!(
                            "{} is not a transfer mutation this daemon serves",
                            method.as_str()
                        ),
                    )),
                }
            })();
            // An admission that no longer stood where the service asked it wrote nothing, and what
            // it says is about this attempt: it is the answer to this call and is not retained, so
            // the same action under an admission that stands is decided as a first admission.
            if let Some(refusal) = admission.refusal() {
                debug_assert!(outcome.is_err(), "a refused admission performed the action");
                return Err(refusal);
            }
            // The outcome is retained before it is returned, so the reply and the record cannot
            // disagree about what happened. The draft methods above recorded their own inside
            // their transaction; this insert leaves an existing row alone and covers the rest.
            let record = match &outcome {
                Ok(value) => {
                    RetainedOutcome::Ok(kr_cbor::to_canonical_vec(value).map_err(|error| {
                        ProtocolError::new(ErrorCode::InvalidArgument, error.to_string())
                    })?)
                }
                Err(error) => RetainedOutcome::Error {
                    code: error.code,
                    detail: error.message.clone(),
                },
            };
            // Recorded before it is returned, so the reply and the record cannot disagree about
            // what happened. When another copy of this action recorded first, that record is the
            // answer both callers get: one action, one receipt.
            let recorded = match service.record_action(&actor, action_id, name, digest, &record) {
                Ok(recorded) => recorded,
                // An action that was carried out is not one that was not: a record that cannot be
                // written or read back now is told as a record that cannot be read, and a
                // transient word would have it sent again as though nothing had been done.
                Err(error) if outcome.is_ok() => {
                    return Err(ControllerError::found_unreadable_on_the_wire(
                        error.into(),
                        RECORDS,
                    ));
                }
                // A refusal that a check of the request alone decided, before anything was done,
                // is the same for every exact copy of the request whatever another copy did: the
                // host knows nothing ran, and says what it said.
                Err(_) if by_the_request.get() => return outcome,
                // Any other refusal that cannot be written down is not told as a definite one, nor
                // as the store's transient word: it can be a word about what another copy of the
                // action did. The record is read instead. It is the answer where the action has
                // one, under the check any retained answer is owed, and where there is none to be
                // read the outcome is not known.
                Err(_) => {
                    return match service.retained_action(&actor, action_id, name, digest) {
                        Ok(Some(retained)) => {
                            found.store(true, Ordering::Release);
                            answer_of(retained)
                        }
                        Ok(None) => Err(ControllerError::refusal_not_recorded()),
                        Err(error @ kr_transfer::TransferError::IdConflict { .. }) => {
                            Err(error.into())
                        }
                        Err(_) => Err(ControllerError::refusal_not_recorded()),
                    };
                }
            };
            match recorded {
                None => outcome,
                // The record is the answer both callers get. The draft writes, an upload's
                // reservation and a chunk record their own action in the transaction that performs
                // it, and hold the journal's lock from the look that decides whether they begin
                // (the record for a create, a discard, a reservation and a chunk, the draft's
                // revision for the other two draft writes, which an earlier attempt's success has
                // moved on) to that commit, so once that call has reached the place it begins an
                // effect, a record that it finds after its own success is its own. The second try
                // of a create or a binding is a call of its own, and the mark is cleared before it.
                // A finish and a cancel let go of the lock between their claim and its
                // completion, so another copy can record in between: any record read for them,
                // and for every other method, is a copy.
                Some(retained) => {
                    let performed_here = outcome.is_ok()
                        && admission.reached()
                        && matches!(
                            method,
                            Method::DraftCreate
                                | Method::DraftUpdate
                                | Method::DraftDiscard
                                | Method::AgentDraftAddAttachment
                                | Method::UploadBegin
                                | Method::UploadChunk
                        );
                    if !performed_here {
                        found.store(true, Ordering::Release);
                    }
                    answer_of(retained)
                }
            }
        })
        .await;
        let copied = copied.load(Ordering::Acquire);
        // The answer first, then the authority it is owed: a refusal replaces what the record
        // held, and is given as a copy that was withheld.
        let reused = answer
            .as_ref()
            .is_err_and(|refusal| refusal.code == ErrorCode::IdConflict);
        Given::checked(answer, copied, reused, || standing.check_retained())
    }

    /// Expires everything whose retention has run out, under the archive's view of its sessions.
    ///
    /// The sweep is queued on a blocking thread as it is asked for, and the answer returned here
    /// holds nothing of the daemon or of this module. While the sweep waits for its thread it holds
    /// the daemon weakly, so a daemon let go meanwhile goes at once, and the sweep, when its turn
    /// comes, does nothing. Once the sweep runs, it holds the daemon until its store work ends: the
    /// daemon's hold on its environment is what keeps a daemon started after it from opening the
    /// store while this sweep still works on it, and two services working on one store at once
    /// would each act on rows the other is changing.
    ///
    /// # Errors
    ///
    /// The answer is the refusal the service decided, [`ErrorCode::ResourceUnavailable`] when the
    /// daemon had gone before the sweep's turn came, or [`ErrorCode::OutcomeUnknown`] when the
    /// blocking task could not report.
    pub fn sweep(
        &self,
        daemon: &Weak<Controller>,
    ) -> impl Future<Output = Answer<Sweep>> + Send + use<> {
        self.queue_sweep(
            daemon,
            #[cfg(test)]
            None,
            #[cfg(test)]
            None,
        )
    }

    /// Waits until the daemon's own sweep loop has ended a sweep, which is the one it makes as it
    /// starts. That sweep asks the host whether its clock may be trusted to let a record go, and a
    /// test that moves the host's clocks by hand has to move them after that question and not
    /// while it is still to come: the answer is read from the clocks as they stand.
    #[cfg(test)]
    pub(crate) async fn until_a_sweep_has_ended(&self) {
        let mut ended = self.sweeps_ended.subscribe();
        let _ = ended.wait_for(|ended| *ended > 0).await;
    }

    /// Queues a sweep as [`TransferModule::sweep`] does, one that stops once the archive has said
    /// which sessions retain, until the test lets it go: the receiver hears it arrive there, and
    /// the sender lets it go on.
    #[cfg(test)]
    pub(crate) fn sweep_paused(
        &self,
        daemon: &Weak<Controller>,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        impl Future<Output = Answer<Sweep>> + Send + use<>,
    ) {
        let (arrived, arrival) = tokio::sync::oneshot::channel();
        let (go, going) = std::sync::mpsc::channel();
        let pause = StorePause { arrived, go: going };
        (arrival, go, self.queue_sweep(daemon, Some(pause), None))
    }

    /// Queues a sweep as [`TransferModule::sweep`] does, one that stops at its first clock
    /// question, after it has read the time and before the host answers, until the test lets it
    /// go: the receiver hears it arrive there, and the sender lets it go on.
    #[cfg(test)]
    pub(crate) fn sweep_paused_at_the_clock(
        &self,
        daemon: &Weak<Controller>,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        impl Future<Output = Answer<Sweep>> + Send + use<>,
    ) {
        let (arrived, arrival) = tokio::sync::oneshot::channel();
        let (go, going) = std::sync::mpsc::channel();
        let pause = StorePause { arrived, go: going };
        (arrival, go, self.queue_sweep(daemon, None, Some(pause)))
    }

    /// Queues the sweep [`TransferModule::sweep`] describes. In this crate's unit tests it carries
    /// the pause a test asked for, if any, and stops there.
    fn queue_sweep(
        &self,
        daemon: &Weak<Controller>,
        #[cfg(test)] pause: Option<StorePause>,
        #[cfg(test)] at_the_clock: Option<StorePause>,
    ) -> impl Future<Output = Answer<Sweep>> + Send + use<> {
        // The registry scan and the sweep are both storage work, so both run on the same blocking
        // task. Reading the registry means holding its lock, and that lock is a task-aware one, so
        // it is taken in its blocking form *inside* the blocking task rather than awaited on the
        // reactor and handed over.
        let daemon = Weak::clone(daemon);
        let service = Arc::clone(&self.service);
        answer(tokio::task::spawn_blocking(move || {
            let owner = daemon.upgrade().ok_or_else(|| {
                ProtocolError::new(
                    ErrorCode::ResourceUnavailable,
                    "the daemon this sweep was for has stopped",
                )
            })?;
            // The sessions of earlier builds that nothing can still send a prompt are settled
            // first, so the sweep that follows reads none of them. A settling that cannot be made
            // is tried again at the next sweep, and this sweep reads the noted sessions as they
            // stand, so it never stops an expiry.
            let _ = settle_the_sessions_of_earlier_builds(&service, &owner);
            // The archive is the authority on what a session keeps. The sweep asks it once, after
            // it has read the attachments, so the answer is a view taken after them.
            let answers = ArchiveAnswers {
                owner: &owner,
                #[cfg(test)]
                pause: std::sync::Mutex::new(pause),
                #[cfg(test)]
                at_the_clock: std::sync::Mutex::new(at_the_clock),
            };
            let swept = service.sweep(&answers).map_err(Into::into);
            // A closure whose insertions were not ended, because its write failed, has them ended
            // here, and the session is refused from here on. A failure is left for the next sweep.
            let _ = end_insertions_of_every_closure(&owner, &service);
            // Only now may the daemon go, and its environment with it.
            drop(owner);
            swept
        }))
    }
}

/// Ends the noting of the sessions of earlier builds once none of them can run a worker
/// ([`TransferService::note_unseen_prompt_sessions`]), which puts what each names under its
/// retention and forgets the sessions ([`TransferService::settle_unseen_prompt_sessions`]).
///
/// The noting was made because a worker of an earlier build may take a draft prompt this host is not
/// told of. A session that cannot run a worker cannot be sent one, so what it names is all it will
/// name. The registry is asked only while sessions are noted, and a registry that cannot be read
/// leaves them noted. Settling removes the noting from the journal, so a journal that holds none
/// costs a sweep one read.
fn settle_the_sessions_of_earlier_builds(
    service: &TransferService,
    owner: &Controller,
) -> kr_transfer::Result<()> {
    if service.noting()? != kr_transfer::Noting::Held {
        return Ok(());
    }
    let noted = service.unseen_prompt_sessions()?;
    if !noted.is_empty() {
        let running = sessions_that_may_run_a_worker(owner, &noted).map_err(|error| {
            kr_transfer::TransferError::RetentionUnavailable {
                detail: error.to_string(),
            }
        })?;
        if !running.is_empty() {
            return Ok(());
        }
    }
    service.settle_unseen_prompt_sessions()?;
    Ok(())
}

/// Returns those of `sessions` whose worker may still be running.
///
/// A session whose closure is recorded has none, and neither has one whose launch failed or one the
/// registry has no record of, which only the archive remembers. Any other session has a worker until
/// the kernel says the process the registry recorded for it has ended: the worker's own record where
/// there is one, otherwise the launcher's. That covers a launch that was fenced, which never reaches
/// a closure record because its worker is never admitted. A process the kernel cannot be asked
/// about, and one the registry records no process for, may be running.
fn sessions_that_may_run_a_worker(
    owner: &Controller,
    sessions: &std::collections::BTreeSet<SessionId>,
) -> Result<std::collections::BTreeSet<SessionId>> {
    use crate::registry::LaunchPhase;

    let mut candidates = Vec::new();
    {
        let registry = owner.registry_handle().blocking_lock();
        let workers = registry.workers()?;
        for session_id in sessions {
            if registry.closure(*session_id)?.is_some() {
                continue;
            }
            let reservation = registry.reservation_for_session(*session_id)?;
            let worker = workers.iter().find(|row| row.session_id == *session_id);
            let launch_over = reservation
                .as_ref()
                .is_some_and(|row| matches!(row.phase, LaunchPhase::Failed | LaunchPhase::Closed));
            if worker.is_none() && (reservation.is_none() || launch_over) {
                continue;
            }
            let process = worker
                .map(|row| row.process_identity.clone())
                .or_else(|| reservation.and_then(|row| row.launcher_identity));
            candidates.push((*session_id, process));
        }
    }
    Ok(candidates
        .into_iter()
        .filter(|(_, process)| {
            process.as_ref().is_none_or(|identity| {
                kr_ipc::identity::process_state(identity) != kr_ipc::identity::ProcessState::Ended
            })
        })
        .map(|(session_id, _)| session_id)
        .collect())
}

/// The line left when the closed sessions of a device's open drafts could not all be settled before
/// its create was counted.
fn say_closures_unsettled() {
    eprintln!(
        "kr-controller: the closed sessions of a device's open drafts could not all be settled \
         before its create was counted; the next sweep or start settles them"
    );
}

/// The answer to a create or a binding at a device's bound: `made`, the first try's, or, when it
/// was refused `QUOTA_EXCEEDED`, the answer of one second try.
///
/// The refusal at a device's bound is kept as the action's outcome, so it is not given on a count
/// that a draft inserted for a closed session since the door settled could have filled. The closed
/// sessions are settled once more, outside the count and its holds, and `try_again` makes the call
/// once more. A refused call wrote nothing: the service's transaction and the action's claim end
/// with the refusal, so a second call starts from the same state as the first. There is no third
/// try, and a refusal of the second is the answer. The other refusal that carries that code, a
/// reply too large to send, is tried the same way and given the same answer.
fn tried_again_at_the_bound<T>(
    made: kr_transfer::Result<T>,
    draft_limit: Option<u64>,
    admission: &TransferAdmission,
    service: &TransferService,
    actor: &ActorId,
    target: Option<SessionId>,
    try_again: impl FnOnce() -> kr_transfer::Result<T>,
) -> kr_transfer::Result<T> {
    if draft_limit.is_none()
        || !matches!(made, Err(kr_transfer::TransferError::QuotaExceeded { .. }))
    {
        return made;
    }
    settle_closures(&admission.controller, service, actor, target);
    // The second call can be answered from a record another copy of this action wrote since the
    // first, without asking the admission: what it finds is then a copy's, so the first try's mark
    // is cleared.
    admission.reached.store(false, Ordering::Release);
    try_again()
}

/// Records as ended each session among those `actor`'s open drafts target, and `target`, that the
/// registry holds a closure for ([`TransferModule::settle_closures_of_open_drafts`]).
///
/// It asks the registry only whether a closure exists, goes on past a session whose record cannot
/// be read, and never holds the registry and the journal together. Whatever fails is left for the
/// sweep and the next start, which write every closure the registry holds.
fn settle_closures(
    owner: &Controller,
    service: &TransferService,
    actor: &ActorId,
    target: Option<SessionId>,
) {
    let mut failed = false;
    let mut asked = service.open_draft_sessions(actor).unwrap_or_else(|_| {
        failed = true;
        std::collections::BTreeSet::new()
    });
    asked.extend(target);
    let mut closed = std::collections::BTreeSet::new();
    if !asked.is_empty() {
        let registry = owner.registry_handle().blocking_lock();
        for session_id in asked {
            match registry.has_closure(session_id) {
                Ok(true) => {
                    closed.insert(session_id);
                }
                Ok(false) => {}
                Err(_) => failed = true,
            }
        }
    }
    if !closed.is_empty() && service.end_session_insertions(&closed).is_err() {
        failed = true;
    }
    if failed {
        say_closures_unsettled();
    }
}

/// Records every session the registry holds a closure for as ended, and fails the insertions the
/// agents of those sessions never confirmed ([`TransferService::end_session_insertions`]).
///
/// This is how a closure is acted on whatever happened to the write that followed it: the daemon
/// stopped between the two, or the write failed. The registry's closures are the record, and what
/// the transfer journal holds is made to agree with them.
///
/// # Errors
///
/// Returns [`ControllerError::RegistryUnavailable`] when the registry cannot be read or the
/// journal cannot be written.
fn end_insertions_of_every_closure(owner: &Controller, service: &TransferService) -> Result<()> {
    let closed = owner
        .registry_handle()
        .blocking_lock()
        .closed_sessions()?
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
    service
        .end_session_insertions(&closed)
        .map(|_| ())
        .map_err(|error| ControllerError::RegistryUnavailable {
            detail: error.to_string(),
        })
}

/// Ends the insertions of every closure the registry holds before the daemon serves a transfer,
/// so a closure recorded by a daemon that stopped before it acted on it refuses a binding for
/// that session from the first request.
///
/// # Errors
///
/// Returns [`ControllerError::RegistryUnavailable`] when the registry or the transfer journal
/// cannot be read or written; the start does not go on then, as it does not for the sessions of
/// earlier builds.
pub async fn end_the_insertions_of_closed_sessions(controller: &Arc<Controller>) -> Result<()> {
    let owner = Arc::clone(controller);
    let service = Arc::clone(controller.transfer().service());
    tokio::task::spawn_blocking(move || end_insertions_of_every_closure(&owner, &service))
        .await
        .map_err(|_| ControllerError::RegistryUnavailable {
            detail: "the transfer service could not end a closed session's insertions".to_owned(),
        })?
}

/// Starts the environment's expiry sweep.
///
/// The sweep holds the daemon weakly between sweeps and while a sweep waits for its thread, and
/// strongly only while a sweep runs ([`TransferModule::sweep`]). A daemon whose owner lets it go
/// therefore lives on for one running sweep at most, and the sweep stops once the daemon has gone.
/// The attachment-chunk endpoint is served by whoever runs the daemon ([`serve_chunks`]).
///
/// # Errors
///
/// Returns [`ControllerError::NotConfigured`] when the transfer service's task list was left
/// poisoned by an earlier failure.
pub fn serve(controller: &Arc<Controller>) -> Result<()> {
    let sweeps = Arc::downgrade(controller);
    let started = tokio::spawn(async move {
        sweep_forever(sweeps).await;
    });
    let mut tasks = controller.transfer().tasks.lock().map_err(|_| {
        ControllerError::NotConfigured(
            "the transfer service's task list was left poisoned by an earlier failure".to_owned(),
        )
    })?;
    tasks.push(started);
    Ok(())
}

/// Binds the environment's attachment-chunk endpoint.
///
/// The caller owns the listener and the task that serves it, so it can release the address at a
/// moment it decides: an in-process restart binds the same endpoint again, and a bind that finds a
/// live listener there is refused rather than silently sharing it.
///
/// # Errors
///
/// Returns [`ControllerError::NotConfigured`] when the endpoint cannot be addressed, or the bind
/// failure when the address is taken.
#[cfg(any(test, feature = "testing"))]
pub fn bind_chunk_endpoint(paths: &kr_ipc::paths::EnvironmentPaths) -> Result<Listener> {
    let endpoint = kr_transfer::chunks::chunk_endpoint(paths).map_err(|error| {
        ControllerError::NotConfigured(format!(
            "the attachment-chunk endpoint cannot be addressed: {error}"
        ))
    })?;
    Ok(Listener::bind(&endpoint)?)
}

/// Accepts attachment-chunk connections until the daemon goes.
///
/// An accept that fails ends the loop, as it does on the control endpoint: a listener that cannot
/// accept has nothing left to serve, and spinning on it would hide that.
/// Serves the attachment-chunk endpoint until the listener fails or this task is stopped.
///
/// The reference to the daemon is weak so that serving an endpoint does not keep a daemon alive.
/// The listener belongs to this task, which means the address is released when whoever spawned it
/// stops it and not before.
pub async fn serve_chunks(controller: Weak<Controller>, listener: Listener) {
    // The connections belong to this loop: ending it ends the ones being served.
    let _ = crate::service::serve_each(&listener, |connection, peer| {
        let controller = controller.upgrade()?;
        Some(async move {
            // The frame bound is the only difference from a control connection. Everything else —
            // the hello, the peer check, the authority registration, the action window and its
            // renewals — is the same code, which is what keeps the two from drifting.
            let _ = controller
                .client(connection, peer, StreamKind::AttachmentChunks)
                .await;
        })
    })
    .await;
}

/// Sweeps expired transfers until the daemon goes.
///
/// It holds nothing of the daemon across an await: the upgrade only asks the module for a sweep,
/// and the answer it then waits for holds neither the daemon nor the module.
async fn sweep_forever(daemon: Weak<Controller>) {
    let mut interval = tokio::time::interval(SWEEP_INTERVAL);
    loop {
        interval.tick().await;
        let Some(swept) = daemon
            .upgrade()
            .map(|controller| controller.transfer().sweep(&daemon))
        else {
            return;
        };
        let _ = swept.await;
        #[cfg(test)]
        if let Some(controller) = daemon.upgrade() {
            controller
                .transfer()
                .sweeps_ended
                .send_modify(|ended| *ended += 1);
        }
    }
}

/// A failed task gives no evidence of settlement. A paste report is idempotent, so ask
/// the worker to retry it. Keep the original error for claims and typed offers.
fn draft_failure(reporting_paste: bool, error: ProtocolError) -> ProtocolError {
    if reporting_paste && error.code == ErrorCode::OutcomeUnknown {
        ProtocolError::new(
            ErrorCode::ResourceUnavailable,
            "the paste report could not be confirmed",
        )
    } else {
        error
    }
}

/// Runs one synchronous service call on a blocking task.
///
/// A dropped connection cannot cancel it: the task owns the work, and only the reply is lost.
async fn blocking<T, F>(work: F) -> Answer<T>
where
    T: Send + 'static,
    F: FnOnce() -> Answer<T> + Send + 'static,
{
    answer(tokio::task::spawn_blocking(work)).await
}

/// What work queued on a blocking task answered, or that it could not say.
async fn answer<T>(queued: tokio::task::JoinHandle<Answer<T>>) -> Answer<T> {
    queued.await.unwrap_or_else(|_| {
        Err(ProtocolError::new(
            ErrorCode::OutcomeUnknown,
            "the transfer service could not report what happened to this action",
        ))
    })
}

/// What a retained outcome answers with.
fn answer_of(retained: RetainedOutcome) -> Answer<ParamsValue> {
    match retained {
        RetainedOutcome::Ok(result) => kr_cbor::decode(&result, &kr_cbor::Limits::DEFAULT)
            .map(ParamsValue::new)
            .map_err(|_| ControllerError::record_unreadable(RECORDS).to_protocol_error()),
        RetainedOutcome::Error { code, detail } => Err(ProtocolError::new(code, detail)),
    }
}

/// The records this module's store keeps, as a repeat is told of them when they cannot be read.
const RECORDS: &str = "transfer actions";

/// The record an action left, read for a repeat of it.
///
/// A store that cannot be read is not one that holds no record: the action may have been carried
/// out, so the repeat is told that what became of it is not known. A reused identifier keeps its
/// code. The lookup cannot tell a first action from a repeat, so a first action on a store that
/// cannot be read is told the same.
fn kept(
    service: &TransferService,
    actor: &ActorId,
    action_id: kr_protocol::scalars::Uuid,
    name: &str,
    digest: kr_protocol::scalars::Digest256,
) -> Answer<Option<RetainedOutcome>> {
    service
        .retained_action(actor, action_id, name, digest)
        .map_err(|error| ControllerError::found_unreadable_on_the_wire(error.into(), RECORDS))
}

fn frame(request_id: RequestId, outcome: Answer<ParamsValue>) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id,
        outcome: match outcome {
            Ok(value) => Outcome::Ok(value),
            Err(error) => Outcome::Error(error),
        },
    })
}

fn parse<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Result<T> {
    params
        .to_typed()
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))
}

/// A draft a prompt names, and the application the prompt is for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PromptedDraft {
    /// The draft.
    pub(crate) draft_id: kr_protocol::ids::DraftId,
    /// The application instance the prompt is for, which the draft must not be written against
    /// another of.
    pub(crate) application_instance_id: kr_protocol::ids::ApplicationInstanceId,
    /// The binding revision of that application the prompt names, which the draft must have been
    /// written under.
    pub(crate) binding_revision: kr_protocol::ids::AgentBindingRevision,
}

/// The draft a prompt names, when the mutation is a prompt that names a draft.
///
/// A queued prompt counts with a submitted one: the session's agent holds it from the moment the
/// worker takes it and may run it long after, and this host is not told when it does.
pub(crate) fn prompted_draft(mutation: &MutationRequest) -> Option<PromptedDraft> {
    if !matches!(
        mutation.method.method(),
        Some(Method::AgentPromptSubmit | Method::AgentPromptQueue)
    ) {
        return None;
    }
    let params = mutation
        .params
        .to_typed::<kr_protocol::agent::AgentPromptParams>()
        .ok()?;
    Some(PromptedDraft {
        draft_id: params.draft_id.0?,
        application_instance_id: params.target.subject.application_instance_id,
        binding_revision: params.target.binding_revision,
    })
}

/// A receipt answers a repeat before a first admission needs this check.
pub(crate) fn confirmed_revision(
    mutation: &MutationRequest,
    supported: bool,
) -> Answer<kr_protocol::ids::DraftRevision> {
    let params: kr_protocol::agent::AgentPromptParams = typed(&mutation.params)?;
    params
        .validate()
        .map_err(|reason| ProtocolError::new(ErrorCode::InvalidArgument, reason))?;
    let revision = kr_protocol::action::expected_draft_revision(&mutation.expected)
        .map_err(|_| ProtocolError::new(ErrorCode::InvalidArgument, "invalid draft revision"))?
        .ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                "a prompt that names a draft needs its revision",
            )
        })?;
    if !supported {
        return Err(ProtocolError::new(
            ErrorCode::UnsupportedCapability,
            "this connection cannot confirm a draft revision",
        ));
    }
    Ok(revision)
}

/// Only prompts that name a draft can use its revision.
pub(crate) fn without_draft(mutation: &MutationRequest) -> Answer<()> {
    if matches!(mutation.expected.as_value(), kr_cbor::CanonicalValue::Map(map)
        if map.get(kr_protocol::action::DRAFT_REVISION_KEY).is_some())
    {
        return Err(ProtocolError::new(
            ErrorCode::InvalidArgument,
            "a draft revision requires a prompt that names a draft",
        ));
    }
    Ok(())
}

pub(crate) fn clear_unsupported() -> ProtocolError {
    ProtocolError::new(
        ErrorCode::UnsupportedCapability,
        "Update the client and host to review and clear draft files.",
    )
}

/// Both doors ask this only after looking up the original frame under current authority.
/// An unchecked request may recover an old answer, but cannot start an action.
pub(crate) fn check_discard(params: &ParamsValue, negotiated: bool) -> Answer<()> {
    if !negotiated {
        return Err(clear_unsupported());
    }
    let discard: kr_protocol::transfer::DraftDiscardParams = typed(params)?;
    if discard.expected_transfer_ids.is_none() && discard.expected_revision.is_none() {
        return Err(clear_unsupported());
    }
    discard
        .validate()
        .map_err(|reason| ProtocolError::new(ErrorCode::InvalidArgument, reason))
}

/// Returns the stored object a transfer mutation acts on, where it names one.
fn subject_of(params: &ParamsValue, method: Method) -> Answer<Option<Subject>> {
    Ok(match method {
        Method::UploadChunk => {
            let params: kr_protocol::transfer::UploadChunkParams = typed(params)?;
            Some(Subject::Transfer(params.transfer_id))
        }
        Method::UploadFinish => {
            let params: kr_protocol::transfer::UploadFinishParams = typed(params)?;
            Some(Subject::Transfer(params.transfer_id))
        }
        Method::UploadCancel => {
            let params: kr_protocol::transfer::UploadCancelParams = typed(params)?;
            Some(Subject::Transfer(params.transfer_id))
        }
        Method::DraftUpdate => {
            let params: kr_protocol::transfer::DraftUpdateParams = typed(params)?;
            Some(Subject::Draft(params.draft_id))
        }
        Method::DraftDiscard => {
            let params: kr_protocol::transfer::DraftDiscardParams = typed(params)?;
            Some(Subject::Draft(params.draft_id))
        }
        Method::AgentDraftAddAttachment => {
            let params: kr_protocol::transfer::AgentDraftAddAttachmentParams = typed(params)?;
            Some(Subject::Draft(params.draft_id))
        }
        _ => None,
    })
}

/// The refusal of an insertion path that no installed integration declared for this contribution.
fn undeclared_path(method: kr_protocol::transfer::InsertionMethod) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::UnsupportedCapability,
        format!(
            "no installed integration declared {} for this contribution",
            method.as_str()
        ),
    )
}

/// Whether the path a contribution asks for is one an installed integration declared.
///
/// A manual terminal workflow puts nothing in front of the agent: the host binds the completed
/// transfer, and the person performs the native operation with the file's path, so it needs no
/// declaration. A verified composer insertion is declared by no integration. A typed submission is
/// declared when an admitted package that uploads to its upstream says, for `prompt_submit`, where
/// the files of a prompt go, and the contribution is what that package declares: the same media
/// types (as sets of lower-case names), the same largest file and count, the same destination
/// (compared as the exact text a person is shown), and a model media capability when it names an
/// image type. `snapshot` is the admissions in force, which are `None` when they could not be
/// computed.
///
/// A package that the reading left out because another admitted package integrates the same
/// command counts as a package that does not declare, not as one that could not be read. For a
/// typed submission the answer is then:
///
/// - `Ok(true)` when any package declares the path, whatever the state of the other packages;
/// - `Ok(false)` when no package declares it and each other package was read or left out for a
///   conflict, so that the caller refuses the path as undeclared;
/// - `RESOURCE_UNAVAILABLE` when no package declares it and a package that was not left out for a
///   conflict could not be read, or the snapshot holds a release back because the index that
///   decides it cannot be read.
///
/// # Errors
///
/// Returns `RESOURCE_UNAVAILABLE` when the admissions could not be computed, or when no package
/// declares the path and one the admissions name could not be read: whether it is declared is not
/// known, and the refusal says nothing of the path.
fn declaration_stands(
    contribution: &kr_protocol::transfer::AttachmentContribution,
    snapshot: Option<&crate::catalogue::admissions::Snapshot>,
    integrations: &crate::catalogue::integrations::Integrations,
) -> Answer<bool> {
    use kr_protocol::transfer::InsertionMethod;

    let not_known = |why: &str| {
        ProtocolError::new(
            ErrorCode::ResourceUnavailable,
            format!("whether an installed integration declared this path is not known: {why}"),
        )
    };
    match contribution.insertion_method {
        InsertionMethod::ManualTerminalWorkflow => Ok(true),
        InsertionMethod::VerifiedComposerInsertion => Ok(false),
        InsertionMethod::TypedSubmission => {
            let snapshot =
                snapshot.ok_or_else(|| not_known("the admissions could not be computed"))?;
            let reading = integrations.read(&snapshot.packages);
            // A connector the reader leaves out because another admitted package integrates the
            // same command is known not to declare: no worker uses it, whatever its manifest says.
            let left_out: Vec<_> = reading
                .conflicting
                .iter()
                .map(|connector| connector.package_digest())
                .collect();
            let mut unread = false;
            for (admitted, read) in reading.packages {
                match read {
                    Ok(package) if declares(&package, contribution) => return Ok(true),
                    Ok(_) => {}
                    Err(_) if left_out.contains(&admitted.package_digest) => {}
                    Err(_) => unread = true,
                }
            }
            if unread {
                Err(not_known("a package could not be read"))
            } else if snapshot.is_partial() {
                // A release the snapshot holds back may declare the path: the refusal would stand
                // as the action's answer after the index reads again.
                Err(not_known("the index of a catalogue could not be read"))
            } else {
                Ok(false)
            }
        }
    }
}

/// Whether `package` declares `contribution` as the files of a prompt.
fn declares(
    package: &kr_worker::broker::catalogue::ReadPackage,
    contribution: &kr_protocol::transfer::AttachmentContribution,
) -> bool {
    use std::collections::BTreeSet;

    let kr_worker::broker::catalogue::ReadPackage::Connector(connector) = package else {
        return false;
    };
    let Some(declared) = &connector.manifest().attachments.0 else {
        return false;
    };
    let routed = connector
        .table()
        .operations
        .as_ref()
        .and_then(|operations| operations.prompt_submit.as_ref())
        .is_some_and(|route| route.attachments.is_some());
    let lower = |types: &[String]| -> BTreeSet<String> {
        types.iter().map(|name| name.to_ascii_lowercase()).collect()
    };
    let names_an_image = contribution
        .accepted_media_types
        .iter()
        .any(|name| name.to_ascii_lowercase().starts_with("image/"));
    routed
        && declared.insertion == kr_plugin_sdk::effect::AttachmentInsertion::UpstreamUpload
        && contribution.operation_id == "prompt_submit"
        && lower(&declared.accepted_media_types) == lower(&contribution.accepted_media_types)
        && declared.max_bytes.get() == contribution.max_byte_len.get()
        && u64::from(declared.max_count.get()) == contribution.max_count.get()
        && declared
            .external_destination
            .0
            .as_ref()
            .map(kr_plugin_sdk::text::Label::as_str)
            == contribution.external_destination.0.as_deref()
        && (contribution.model_media_capability || !names_an_image)
}

fn typed<T: kr_protocol::wire::WireMessage>(params: &ParamsValue) -> Answer<T> {
    params
        .to_typed()
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
}

fn encode<T: serde::Serialize>(value: &T) -> Answer<ParamsValue> {
    ParamsValue::from_typed(value)
        .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))
}

impl TransferModule {
    /// Read the actor's draft and its optional settlement from a single store snapshot.
    pub(crate) async fn paste_read(
        &self,
        actor: ActorId,
        params: kr_protocol::paste::InputPasteReadParams,
    ) -> Answer<kr_protocol::paste::InputPasteReadResult> {
        let service = Arc::clone(&self.service);
        blocking(move || Ok(service.paste_read(&actor, &params)?)).await
    }
}

/// The products this host pastes a file's path for: the ones whose prompt it has measured.
///
/// The table is empty in every shipped build, so a shipped host claims a paste for no program until
/// a product is added after its code has been read and the paste has been tried by hand. A build
/// made for tests, which compiles the `testing` feature or the tests themselves, has one entry, so
/// that the cases of a successful paste can run.
#[cfg(not(any(test, feature = "testing")))]
const PASTE_MEASURED: &[kr_protocol::signal::SignalAgent] = &[];

/// The products this host pastes a file's path for, in a build that is made for tests only.
#[cfg(any(test, feature = "testing"))]
const PASTE_MEASURED: &[kr_protocol::signal::SignalAgent] =
    &[kr_protocol::signal::SignalAgent::ClaudeCode];

/// The schema version at which an environment's transfers journal holds each draft's binding
/// revision in a column: the version a rollback brings the journal back from
/// ([`bring_the_journal_back`]).
pub const JOURNAL_VERSION_WITH_THE_COLUMN: i64 = kr_transfer::store::COLUMN_VERSION;

/// The schema version at which an environment's transfers journal holds the settlements of pastes:
/// the version a rollback brings the journal back from ([`bring_the_journal_back_from_the_pastes`]).
/// It does not follow the present schema: no step goes back from that.
pub const JOURNAL_VERSION_WITH_THE_PASTES: i64 = kr_transfer::store::BEFORE_OFFERS_VERSION;

/// The schema version a journal is brought back to: the one the release before reads.
pub const JOURNAL_VERSION_BROUGHT_BACK_TO: i64 = kr_transfer::store::BEFORE_PASTES_VERSION;

/// Brings an environment's transfers journal at `journal` back from the version that holds each
/// draft's binding revision in a column, for a rollback to a release that reads the journal
/// without it, and says whether it did.
///
/// Every daemon of the environment has stopped and its lock is held. The revisions the column
/// holds are first kept in the store beside the journal, then the version moves; a failure leaves
/// the journal at the version it was and is returned as the reason. A journal that is not there,
/// or is at any other version, is not opened.
///
/// # Errors
///
/// Returns the refusal when the journal cannot be read or the step fails.
pub fn bring_the_journal_back(
    journal: &std::path::Path,
    environment_id: kr_protocol::ids::EnvironmentId,
) -> std::result::Result<bool, ProtocolError> {
    kr_transfer::Store::bring_back_from_the_column_version(journal, environment_id)
        .map_err(|error| error.to_protocol_error())
}

/// Brings an environment's transfers journal at `journal` back from the version that holds the
/// settlements of pastes, for a rollback to a release that does not read them, and says whether it
/// did.
///
/// Every daemon of the environment has stopped and its lock is held. Only the version moves, and a
/// failure leaves the journal at the version it was. A journal that is not there, or is at any other
/// version, is not changed.
///
/// # Errors
///
/// Returns the refusal when the journal cannot be read or the step fails.
pub fn bring_the_journal_back_from_the_pastes(
    journal: &std::path::Path,
) -> std::result::Result<bool, ProtocolError> {
    kr_transfer::Store::bring_back_from_the_paste_version(journal)
        .map_err(|error| error.to_protocol_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_paste_report_retries_when_the_blocking_task_loses_its_result() {
        let lost = || ProtocolError::new(ErrorCode::OutcomeUnknown, "lost");
        assert_eq!(
            draft_failure(true, lost()).code,
            ErrorCode::ResourceUnavailable
        );
        assert_eq!(draft_failure(false, lost()).code, ErrorCode::OutcomeUnknown);
        let refused = ProtocolError::new(ErrorCode::DraftConflict, "refused");
        assert_eq!(draft_failure(true, refused).code, ErrorCode::DraftConflict);
    }

    /// A boot that the host's record of boots told apart from every other is read with its
    /// counter; a boot it found spoiled, or never recorded, is read as no boot, so the service
    /// ends every offered snapshot by its wall time alone.
    #[test]
    fn only_a_boot_the_record_vouches_for_is_read_with_its_counter() {
        use crate::attention::order::BootState;
        use kr_ipc::clock::ManualSharedClock;
        use kr_protocol::ids::BootEpoch;

        let shared = ManualSharedClock::new();
        shared.advance(std::time::Duration::from_millis(4_321));
        let epoch = BootEpoch::new(7);
        let reading_in = |state| {
            let boot = crate::boots::BootClock::new(Arc::new(shared.clone()), epoch);
            let clock = DaemonWall::new(crate::service::WallClock::from_fn(|| 1_000), boot, state);
            kr_transfer::Clock::boot(&clock)
        };

        assert_eq!(
            reading_in(BootState::Known(3)),
            Some(kr_transfer::BootReading {
                epoch,
                elapsed_ms: 4_321,
            })
        );
        assert_eq!(reading_in(BootState::Spoiled), None);
        assert_eq!(reading_in(BootState::Unknown), None);
    }

    /// KR-REQ-12.29: whether a typed submission is declared is decided from the admissions, so
    /// admissions that could not be computed leave it not known, which is a refusal that says
    /// nothing of the path and may be asked again. A manual terminal workflow needs no
    /// declaration and a verified composer insertion has none, whatever the admissions are.
    #[test]
    fn a_typed_submission_is_not_decided_without_the_admissions() {
        use kr_protocol::scalars::{Nullable, U64};
        use kr_protocol::transfer::{AttachmentContribution, InsertionMethod};

        let by = |insertion_method| AttachmentContribution {
            operation_id: "prompt_submit".to_owned(),
            accepted_media_types: vec!["application/octet-stream".to_owned()],
            max_byte_len: U64::new(1024),
            max_count: U64::new(2),
            insertion_method,
            external_destination: Nullable::null(),
            model_media_capability: false,
        };
        let integrations = crate::catalogue::integrations::Integrations::new();

        let answers: Vec<_> = [
            InsertionMethod::TypedSubmission,
            InsertionMethod::ManualTerminalWorkflow,
            InsertionMethod::VerifiedComposerInsertion,
        ]
        .into_iter()
        .map(|method| {
            declaration_stands(&by(method), None, &integrations).map_err(|refusal| refusal.code)
        })
        .collect();

        assert_eq!(
            answers,
            vec![Err(ErrorCode::ResourceUnavailable), Ok(true), Ok(false)]
        );
    }

    /// A sweep that has begun holds its daemon until its store work ends. The daemon's hold on its
    /// environment is what keeps a daemon started after it from opening the transfer store while
    /// this sweep still works on it, so for as long as the sweep works, every daemon started on the
    /// environment is refused; once it ends, one is not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_sweep_that_has_begun_keeps_its_daemon_until_its_store_work_ends() {
        use crate::service::net::tests::{daemon, setup, started};

        let temp = kr_ipc::testing::TempHost::create();
        let boot_identity = kr_ipc::identity::boot_identity().expect("a boot identity");
        let controller = daemon(&temp).await;
        let held = Arc::downgrade(&controller);

        // A sweep that stops where its store work starts, and says so. The daemon's own sweeps
        // never stop there, so the sweep that arrives is this one.
        let (arrived, go, swept) = controller.transfer().sweep_paused(&held);
        tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
            .await
            .expect("the sweep reaches its store work in time")
            .expect("the sweep says it has arrived");

        // The daemon is let go while that sweep works on the store.
        drop(controller);
        for _ in 0..25 {
            match Controller::start(setup(&temp, boot_identity.clone())).await {
                Err(ControllerError::AlreadyRunning { .. }) => {}
                Ok(_) => panic!(
                    "a daemon took the environment while an earlier daemon's sweep worked on its store"
                ),
                Err(error) => panic!("a daemon was refused for another reason: {error}"),
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(held.strong_count() > 0, "the sweep still holds its daemon");

        // Once the sweep ends, its daemon goes, and another daemon takes the environment.
        let _ = go.send(());
        swept.await.expect("the sweep runs");
        drop(started(|| Controller::start(setup(&temp, boot_identity.clone()))).await);
    }

    /// A closure's write holds its daemon until its store call has returned, as a sweep does,
    /// though the task that waits on the write is dropped meanwhile, as a runtime that shuts down
    /// drops it. The write here stops after its store call and before it lets the daemon go: for
    /// as long as it stands there, every daemon started on the environment is refused; once it
    /// goes on, one is not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_closures_write_that_has_begun_keeps_its_daemon_until_its_store_work_ends() {
        use crate::service::net::tests::{daemon, setup, started};

        let temp = kr_ipc::testing::TempHost::create();
        let boot_identity = kr_ipc::identity::boot_identity().expect("a boot identity");
        let controller = daemon(&temp).await;
        let held = Arc::downgrade(&controller);

        // A write that stops once its store call has returned, and says so.
        let (arrived, go, ending) = controller
            .transfer()
            .session_ended_paused(&held, SessionId::new(kr_ipc::new_uuid()));
        tokio::time::timeout(std::time::Duration::from_secs(30), arrived)
            .await
            .expect("the write reaches the end of its store work in time")
            .expect("the write says it has arrived");

        // The task that waits on the write is dropped and the daemon is let go while the write
        // stands after its store call, before it lets the daemon go.
        drop(ending);
        drop(controller);
        for _ in 0..25 {
            match Controller::start(setup(&temp, boot_identity.clone())).await {
                Err(ControllerError::AlreadyRunning { .. }) => {}
                Ok(_) => panic!(
                    "a daemon took the environment while an earlier daemon's write still held its daemon"
                ),
                Err(error) => panic!("a daemon was refused for another reason: {error}"),
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(held.strong_count() > 0, "the write still holds its daemon");

        // Once the write ends, its daemon goes, and another daemon takes the environment.
        let _ = go.send(());
        drop(started(|| Controller::start(setup(&temp, boot_identity.clone()))).await);
    }

    #[test]
    fn the_daemon_serves_the_draft_and_media_group() {
        for method in [
            Method::UploadBegin,
            Method::UploadStatus,
            Method::UploadChunk,
            Method::UploadFinish,
            Method::UploadCancel,
            Method::DownloadBegin,
            Method::DownloadChunk,
            Method::DraftCreate,
            Method::DraftRead,
            Method::DraftUpdate,
            Method::DraftDiscard,
            Method::AgentDraftAddAttachment,
        ] {
            assert!(
                TransferModule::serves(method),
                "{} belongs to this service",
                method.as_str()
            );
        }
        // Submission is an agent mutation performed by the worker that owns the session. It is not
        // in this group and this service never performs it.
        assert!(!TransferModule::serves(Method::AgentPromptSubmit));
        assert!(!TransferModule::serves(Method::SessionCreate));
        assert!(!TransferModule::serves(Method::DiffApply));
    }

    #[test]
    fn every_transfer_method_the_daemon_serves_is_reachable_from_a_local_caller() {
        use kr_protocol::actor::ActorIngress;
        use kr_protocol::authority::AuthorityDecision;

        for method in [
            Method::UploadBegin,
            Method::UploadStatus,
            Method::UploadChunk,
            Method::UploadFinish,
            Method::UploadCancel,
            Method::DownloadBegin,
            Method::DownloadChunk,
            Method::DraftCreate,
            Method::DraftRead,
            Method::DraftUpdate,
            Method::DraftDiscard,
            Method::AgentDraftAddAttachment,
        ] {
            let decision = kr_protocol::method::decide(
                method.as_str(),
                method.entry().version,
                ActorIngress::LocalIpc,
            );
            assert!(
                matches!(decision, AuthorityDecision::Listed(_)),
                "{} is not reachable from a local caller",
                method.as_str()
            );
        }
    }
}
