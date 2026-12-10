//! This computer as a device that pairs with hosts.
//!
//! One [`Device`] holds everything pairing needs on this computer: its keys and name, its attempt
//! budget and its records of hosts on its own disk, the origin it sends codes through, the one
//! attempt it may be making, and an invitation read from the pasteboard and not yet used. The
//! commands reach it and nothing else does; what the page is sent is [`PairingView`], which holds
//! no secret, key, transcript or identifier.
//!
//! ```text
//!   <app data>/secrets          keys and the budget's key, when the platform has no store
//!   <app data>/pairing-budget   this computer's tries with each code ([`BUDGET_DIRECTORY`])
//!   <app data>/pairing          the hosts it is paired with, and an attempt still waiting
//!                               ([`HOSTS_DIRECTORY`])
//!   <app data>/pairing-origin   the origin it sends codes through, when it is not the default
//!   <app data>/release-matrix   the copy of the signed release matrix it last accepted
//!                               ([`RELEASE_MATRIX_DIRECTORY`])
//! ```

pub mod hosts;
pub mod identity;
mod settle;
pub mod usefile;

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use companion_platform::scan::Sources;
use kr_client::pairing::candidate::{AttemptState, Candidate, CandidateRoom, Pairing};
use kr_client::pairing::checkpoint::PairingId;
use kr_client::pairing::clock::DeviceClock;
use kr_client::pairing::failure::{FailureKind, PairingFailure};
use kr_client::pairing::invitation::{Invitation, InvitationSummary, origin_host, read_invitation};
use kr_client::pairing::link::{EndpointPool, HostLink, IrohLink};
use kr_client::pairing::paired::{
    AttemptKey, ClearFailure, ForgetOutcome, PairedHost, PairedHosts, Records, Resumable,
    StopOutcome,
};
use kr_client::pairing::room::RoomConnector;
use kr_client::services::matrix::Pins;
use kr_client::services::matrix::reader::{MatrixReader, PERIOD, RealPace, Seen, Wall};
use kr_client::services::{ManagedPairingAdmission, PairingAdmissions, ServiceHttp};
use kr_crypto::store::SecretStore;
use kr_pairing::budget::DurableClientBudgetStore;
use kr_pairing::code::EnteredCode;
use kr_pairing::platform::PairingClock;
use kr_protocol::hello::PACKAGE_VERSION;
use kr_protocol::ids::{BuildId, DeviceId};
use kr_protocol::invitation::{DEFAULT_RENDEZVOUS_ORIGIN, default_rendezvous_origin};
use kr_protocol::pairing::{DeviceName, RendezvousOrigin};
use kr_protocol::service::GatewayOrigin;
use serde::Serialize;
use tokio::sync::watch;
pub use usefile::UseRead;

pub use hosts::{Contact, HostRow};
pub use identity::{DeviceIdentity, this_computer};
pub use settle::Holding;
use settle::Listed;

use crate::error::{CommandError, Result};
use crate::lease::LeaseDesk;
use crate::machines::{Machines, Offering};

/// How long a pasted invitation is held before it is dropped unused.
pub const HELD_FOR: Duration = Duration::from_secs(5 * 60);

/// What a start, the start of a held invitation and a change of the service are refused with while
/// the owner of a stop still waits for the attempt to end.
const NOT_ENDED: &str = "the attempt has not ended yet";

/// What a command that needs the choice of host is refused with before the first settle has read
/// it.
const NOT_SETTLED: &str = "this computer has not read its saved choice of host yet";

/// What a start, the start of a held invitation and a change of the service are refused with while
/// a host is being forgotten: the forget stops the attempt first, and no attempt begins before it
/// has written.
const FORGETTING: &str = "a host is being forgotten: try again when that is done";

/// How long a forget waits for the attempt of this device to end. A forget that the attempt keeps
/// waiting longer fails: the host stays listed and the choice stays, and the attempt has been
/// stopped.
const FORGET_WAITS_FOR_ATTEMPT: Duration = Duration::from_secs(30);

/// What a stop answers when the attempt ended but the clear of what it stored did not finish.
const UNCONFIRMED: &str =
    "the attempt ended, but this computer could not confirm that what it stored is cleared";

/// What a stop answers when the application stopped before the attempt could be ended.
const UNENDED: &str = "the application stopped before the attempt could be ended";

/// The directory of this computer's tries with each code, under the application's data directory.
pub const BUDGET_DIRECTORY: &str = "pairing-budget";

/// The directory of the hosts this computer is paired with, under the application's data
/// directory.
pub const HOSTS_DIRECTORY: &str = "pairing";

/// The directory of the copy of the signed release matrix this computer last accepted, under the
/// application's data directory.
pub const RELEASE_MATRIX_DIRECTORY: &str = "release-matrix";

/// The origin codes go through, as the page shows and changes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OriginView {
    /// The canonical origin.
    pub origin: String,
    /// Its host name, which is what a person is shown.
    pub host: String,
    /// True when it is the origin KalaReach ships with.
    pub is_default: bool,
}

impl OriginView {
    fn of(origin: &RendezvousOrigin) -> Self {
        Self {
            origin: origin.as_str().to_owned(),
            host: origin_host(origin).to_owned(),
            is_default: origin.as_str() == DEFAULT_RENDEZVOUS_ORIGIN,
        }
    }
}

/// Everything the pairing screen shows. None of it is a secret, a key, a transcript, a code or an
/// identifier.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PairingView {
    /// The origin codes go through.
    pub origin: OriginView,
    /// The name this computer offers a host.
    pub device_name: String,
    /// Where the attempt has got to.
    pub state: AttemptState,
    /// What a person is shown of an invitation taken in and not yet used.
    pub invitation: Option<InvitationSummary>,
    /// Where this device reads a code from, besides the pasteboard.
    pub sources: Sources,
    /// The hosts this computer is paired with. Empty, and no answer, where `hosts_known` is false.
    pub hosts: Vec<HostRow>,
    /// False when the list of paired hosts could not be read: `hosts` is then empty and says
    /// nothing of the hosts this computer is paired with.
    pub hosts_known: bool,
    /// False when which host is in use is not known. Every row then says `in_use` false, which says
    /// nothing of the host that is in use: no screen marks a row as in use from it.
    pub in_use_known: bool,
    /// False until the first settle step has run: no read of the choice was made yet, so
    /// `in_use_known` says nothing of a read that could not tell.
    pub in_use_settled: bool,
}

/// Only a successful local send can suppress another send of the same view.
#[derive(Debug)]
struct Publication {
    view: PairingView,
    sent: bool,
}

/// The two members of the pairing view that say whether a read told what it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Known {
    hosts: bool,
    in_use: bool,
}

/// What taking an invitation in found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct IntakeView {
    /// The invitation, when there was one and it is held for the person to use.
    pub invitation: Option<InvitationSummary>,
    /// Why nothing is held, when nothing is.
    pub failure: Option<FailureKind>,
    /// True when the pasteboard held an invitation and was cleared.
    pub cleared: bool,
    /// True when the invitation named another service and the person declined it.
    pub declined: bool,
    /// True when nothing was taken in because the person closed the scanner or the picker, or
    /// because a newer intake, a stop or an attempt came first. It is not a failure.
    pub cancelled: bool,
}

impl IntakeView {
    /// Nothing was taken in, and nothing is wrong.
    #[must_use]
    pub const fn cancelled() -> Self {
        Self {
            invitation: None,
            failure: None,
            cleared: false,
            declined: false,
            cancelled: true,
        }
    }
}

/// One intake of an invitation: it holds what it reads only while it is the one under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Intake(u64);

/// Which intake is under way, by number, and whether it has read its text.
#[derive(Default)]
struct Intaking {
    number: u64,
    /// The text is read. What remains is the person's answer to the alert, and holding.
    read: bool,
}

/// An invitation taken in, held until it is used, dropped or too old.
struct Held {
    invitation: Invitation,
    read_at: Instant,
    /// The wall clock at the reading, because a phone's monotonic clock stops while it sleeps.
    read_wall: std::time::SystemTime,
}

impl Held {
    fn is_stale(&self) -> bool {
        self.read_at.elapsed() >= HELD_FOR
            || self
                .read_wall
                .elapsed()
                .is_ok_and(|elapsed| elapsed >= HELD_FOR)
    }
}

/// The attempt on this computer: the task that runs it, and the owner that is ending it.
#[derive(Default)]
struct Running {
    task: Option<tauri::async_runtime::JoinHandle<()>>,
    /// The owner that ends the attempt, and the outcome it tells when it is done. It is set in the
    /// hold that takes `task` and cleared by the owner's guard once the stored file is cleared and
    /// the state is reset, so no instant has the task taken, this unset and the old task able to
    /// write. A start is refused while it is set, because an attempt admitted before then would
    /// lose its file and its state to the owner.
    ending: Option<watch::Receiver<Option<Ended>>>,
    /// How many forgets hold the orders that keep a new attempt from beginning (see
    /// [`ForgetOrder`]).
    forgetting: usize,
}

impl Running {
    /// Why a start, or a change of the service, is refused now: the owner of a stop still waits
    /// for the attempt to end, a forget is under way, or `running_words` when an attempt runs.
    /// `None` when none of these does.
    fn refusal(&self, running_words: &'static str) -> Option<CommandError> {
        if self.ending.is_some() {
            return Some(CommandError::refused(NOT_ENDED));
        }
        if self.forgetting > 0 {
            return Some(CommandError::refused(FORGETTING));
        }
        self.task
            .as_ref()
            .is_some_and(|task| !task.inner().is_finished())
            .then(|| CommandError::refused(running_words))
    }
}

/// What orders a forget against the attempt of this device. While it stands a start is refused, so
/// no attempt begins between the end of the one that was stopped and the forget's write; it is let
/// go when the forget has written or has failed.
pub struct ForgetOrder {
    device: Arc<Device>,
}

impl Drop for ForgetOrder {
    fn drop(&mut self) {
        let mut running = lock(&self.device.running);
        running.forgetting = running.forgetting.saturating_sub(1);
    }
}

/// How the owner's work ended, told to every stop that waits for it.
#[derive(Clone)]
enum Ended {
    /// The attempt's task ended, what it stored is cleared and the state is reset.
    Cleared,
    /// The task ended and the records refused to clear what it stored.
    Refused(CommandError),
    /// The task ended, the stop is not proved: the stored attempt was not marked as stopped, and
    /// the removal of what it stored ran and is not proved durable, so a later start may take the
    /// attempt up. The words are the store's own.
    NotProved(CommandError),
    /// The task ended but the owner stopped before it knew whether the clear was done.
    Unconfirmed,
    /// The owner stopped before the task was known to have ended.
    Unended,
}

/// The one owner of an attempt's end. It marks the stored attempt as stopped, awaits the aborted
/// task, clears what the attempt stored, resets the state, releases the mark and tells the stops
/// that wait. When it is dropped before it has an outcome (a panic, or a runtime that closes) its
/// guard does the rest.
struct Ending {
    device: Arc<Device>,
    told: watch::Sender<Option<Ended>>,
    outcome: Option<Ended>,
    /// Whether the attempt's task is known to have ended.
    ended: bool,
}

impl Ending {
    /// Ends the attempt: no bound on the wait for `task`, because an abort acts only when the task
    /// yields, and a task inside a blocking call cannot be ended; the hold on starts stays until it
    /// is.
    ///
    /// The stored attempt is read and marked as stopped in one call first, so that from then on no
    /// launch takes it up and the store refuses two writes of the aborted task: the first write of
    /// its pairing and its update of the attempt. Its own clears leave the file, and this owner's
    /// clear removes it once the pairing is seen; a pairing recorded before the mark stays, and the
    /// naming of a pairing and the settling of a checkpoint keep their own rules. The call waits
    /// for the records' writer lock, with no bound, as the task's own writes do. An attempt that
    /// ended before this call, by a process end or a call that did not mark it, is not protected: a
    /// launch takes it up.
    ///
    /// The call is made once more after the task has ended, whatever the first answered. The
    /// second answer says whether the stop is protected (a durable mark or a durably absent file),
    /// except that a mark that the first call proved durable stays proved for the same attempt. What
    /// is seen before the file is cleared is the union of the listed pairings of the host that the
    /// first call's attempt names, the pairing of the second call's attempt, and every listed
    /// pairing where either call could not read the file, since no key names its pairing.
    async fn run(mut self, task: Option<tauri::async_runtime::JoinHandle<()>>) {
        // Inline, as the records' other writes are.
        let first = self.device.pairing.hosts.mark_stopped();
        if let Some(task) = task {
            let _ = task.await;
        }
        self.ended = true;
        if let StopOutcome::Unreadable(failure) | StopOutcome::NotProved { error: failure, .. } =
            &first
        {
            tracing::warn!(%failure, "the stop could not mark the waiting attempt");
        }
        // The task has ended, so only this stop writes the file now: the one call reads and marks
        // again, whatever the first answered. A file that the task replaced, or cleared, or that a
        // newer attempt took after the first call is what this call reads.
        let second = self.device.pairing.hosts.mark_stopped();
        // The clear is the one of the attempt that the call named, so a newer attempt that took
        // the file after the call keeps it. With no key (no file at the call, or a file that
        // could not be read) it clears whatever file stands then: one that the aborted task made
        // after the call, or a newer attempt that another instance stored after it. It is inline,
        // as the records' other writes are: the hold on starts stands until this has returned or
        // unwound, so no clear can be queued behind a hold that was released.
        //
        // Before the clear, under the choice gate, the pairing that the stopped attempt made is
        // seen, so no pass takes a pairing that the person stopped. A write that fails ends the
        // step and the file is not cleared. Where a mark was written, the file says the pairing is
        // not owed and the next launch does the same two steps. A mark that failed takes the same
        // two steps with the attempt that the call read: a clear with no write of what was seen
        // would leave the pairing to the next decision.
        //
        // The stop is protected where the second call proves the mark durable or the file durably
        // absent, or where it names the attempt that the first call proved marked: a clear that
        // then fails leaves a file that a later start ends. Where it is not, a clear whose removal
        // ran and whose proof failed leaves a stop that is not proved; a clear whose removal did
        // not run is refused, with the error that it was.
        let protected = match (&first, &second) {
            (_, StopOutcome::Marked(_) | StopOutcome::Absent) => true,
            (StopOutcome::Marked(marked), StopOutcome::NotProved { attempt, .. }) => {
                attempt.as_ref() == Some(marked)
            }
            _ => false,
        };
        // What is seen is the union of what each read names: the listed pairings of the host that
        // the first call's attempt names, the pairing of the attempt that the second call names,
        // and every listed pairing where either read could not be read. An absent file at the
        // second call does not mean that the task recorded nothing.
        let every = matches!(first, StopOutcome::Unreadable(_))
            || matches!(second, StopOutcome::Unreadable(_));
        let seen = self.device.see_stop(key_of(&first), key_of(&second), every);
        self.outcome = Some(match (seen, key_of(&second)) {
            (Err(refusal), _) => Ended::Refused(refusal),
            (Ok(()), Some(key)) => cleared(
                self.device.pairing.hosts.clear_stopped_attempt_of(key),
                protected,
            ),
            // With no key (no file at the call, or a file that could not be read) it clears
            // whatever file stands then: one that the aborted task made after the call, or a newer
            // attempt that another instance stored after it.
            (Ok(()), None) => cleared(self.device.pairing.hosts.clear_attempt(), protected),
        });
        self.device.progress.send_replace(AttemptState::Idle);
        let device = Arc::clone(&self.device);
        drop(self);
        // Lets what the release woke run first. On the usual path the stop's wake sits in this
        // worker's LIFO slot and runs before the notice; with the slot off, the budget spent or a
        // maintenance tick it may not, and nothing here depends on the order: the mark is already
        // released and the outcome told.
        tokio::task::yield_now().await;
        (device.changed)();
    }
}

/// The attempt that a stop's call named: one that it marked, or that it found and could not prove
/// marked. None where it found no file or one that could not be read.
const fn key_of(outcome: &StopOutcome) -> Option<&AttemptKey> {
    match outcome {
        StopOutcome::Marked(key)
        | StopOutcome::NotProved {
            attempt: Some(key), ..
        } => Some(key),
        StopOutcome::Absent
        | StopOutcome::Unreadable(_)
        | StopOutcome::NotProved { attempt: None, .. } => None,
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        let outcome = self.outcome.take().unwrap_or_else(|| {
            if self.ended {
                self.device.progress.send_replace(AttemptState::Idle);
                Ended::Unconfirmed
            } else {
                Ended::Unended
            }
        });
        lock(&self.device.running).ending = None;
        // An answer always follows the release.
        self.told.send_replace(Some(outcome));
    }
}

/// This computer as a device that pairs with hosts.
pub struct Device {
    identity: DeviceIdentity,
    pairing: Arc<Pairing>,
    origin_file: PathBuf,
    origin: Mutex<RendezvousOrigin>,
    held: Mutex<Option<Held>>,
    /// The intake under way: a newer one, a stop and an attempt's start void it.
    intake: Mutex<Intaking>,
    /// The number of the intake under way, told whenever it changes, so a wait that holds what an
    /// intake read can end the moment that intake is void.
    intake_number: watch::Sender<u64>,
    sources: Mutex<Sources>,
    running: Mutex<Running>,
    /// How long a forget waits for the attempt to end.
    #[cfg(feature = "testing")]
    forget_wait: Mutex<Duration>,
    progress: watch::Sender<AttemptState>,
    contact: Mutex<BTreeMap<DeviceId, Contact>>,
    /// What the settle step last saw of the pairing this application's commands go to, kept across
    /// runs in `use_file`. The step is its only setter ([`Self::settle`]): it holds a pairing, or
    /// none, that a read of the file and the list said together, and a read that failed says that
    /// nothing is known. Until the first settle, it is unknown, which is not none.
    in_use: Mutex<InUse>,
    /// The last attempt to emit a view, including the result of the local call.
    shown: Mutex<Option<Publication>>,
    #[cfg(feature = "testing")]
    publication_waits: std::sync::atomic::AtomicUsize,
    #[cfg(feature = "testing")]
    views_built: std::sync::atomic::AtomicUsize,
    use_file: PathBuf,
    /// Why the file that keeps the host in use could not be brought to the shape this build reads,
    /// while it could not. An attempt is refused until it is on disk: a pairing that an attempt
    /// recorded before then would be read as old data at the next start.
    unmigrated: Mutex<Option<NotMigrated>>,
    /// Runs work under the application's choice gate, the one lock against another writer of the
    /// file that keeps the host in use. The application gives it once the device is stored.
    gate: OnceLock<Gate>,
    /// What gives a host this computer's membership lease, when it has any to give.
    leases: Option<LeaseDesk>,
    /// The reader of the signed release matrix the managed service publishes, when this computer
    /// asks that service for anything and holds the keys its matrix is verified against.
    matrix: Option<MatrixReader>,
    /// Where this computer reaches the managed service, when it asks that service for anything:
    /// what the holder of the account's computers is made over.
    reach: Option<(GatewayOrigin, Arc<dyn ServiceHttp>)>,
    /// The holder of the account's computers, made when it is first asked for.
    listed_computers: Mutex<Option<Arc<Machines>>>,
    changed: Box<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for Device {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Device")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

/// What this application knows of the pairing its commands go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InUse {
    /// Nothing is known: the choice was not read, or its file or the list of pairings could not be.
    /// A command that needs the choice is refused with these words, and the choice is never read
    /// as none.
    Unknown(String),
    /// A read of the choice and of the list says that no host is in use.
    Nothing,
    /// A read of the choice and of the list says that this pairing is in use.
    Pairing(PairingId),
}

/// What a settle step read, and what it asks of the application's state. The sentences that follow
/// an act say of what stands only what is here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settle {
    /// What the step saw of the pairing in use, which the device now remembers.
    pub seen: InUse,
    /// What the device remembered before the step.
    pub before: InUse,
    /// The pairings that the list held when the step read it, or none where the list could not be
    /// read: an empty list is a list that holds none.
    pub listed: Option<Vec<PairingId>>,
    /// Whether the choice that the contact owner holds no longer stands: it is a keeper's choice
    /// of a pairing that `seen` does not name.
    pub ends: bool,
}

impl Settle {
    /// Whether the memory named a pairing before the step and does not name that one now: the
    /// session links that were opened for it follow it.
    #[must_use]
    pub fn left_a_pairing(&self) -> bool {
        self.before
            .pairing()
            .is_some_and(|before| self.seen.pairing() != Some(before))
    }

    /// What the list held of the host `host` when the step read it: `Some(true)` when a pairing
    /// with it was listed, `Some(false)` when none was, and none where the list could not be read.
    #[must_use]
    pub fn lists(&self, host: DeviceId) -> Option<bool> {
        self.listed
            .as_ref()
            .map(|listed| listed.iter().any(|id| id.host_device_id == host))
    }
}

impl InUse {
    /// Whether a settle step has set the memory: it starts as the words of [`NOT_SETTLED`], which
    /// no step writes.
    fn settled(&self) -> bool {
        !matches!(self, Self::Unknown(words) if words == NOT_SETTLED)
    }

    /// The pairing that a read named, when it named one.
    #[must_use]
    pub fn pairing(&self) -> Option<PairingId> {
        match self {
            Self::Pairing(id) => Some(*id),
            Self::Unknown(_) | Self::Nothing => None,
        }
    }
}

/// The listed pairing that `mark` names, among `listed`.
fn listed_as(listed: &[PairedHost], mark: usefile::Mark) -> Option<PairingId> {
    listed
        .iter()
        .map(PairingId::of)
        .find(|id| usefile::Mark::of(id) == mark)
}

/// The digests of the pairings in `listed`.
fn marks_of(listed: &[PairedHost]) -> BTreeSet<usefile::Mark> {
    listed
        .iter()
        .map(|each| usefile::Mark::of(&PairingId::of(each)))
        .collect()
}

/// The ONE listed pairing with the host identity `host`; none when no pairing or two declare it
/// (the writers cannot make two, so that is a damaged file's case).
fn only_declaring(listed: &[PairedHost], host: DeviceId) -> Option<PairingId> {
    let mut declared = listed.iter().filter(|each| each.host_device_id == host);
    let only = declared.next()?;
    declared.next().is_none().then(|| PairingId::of(only))
}

/// Brings the file at `file` to the shape this build reads. It sets no memory of the host in use:
/// the settle step that ends the act that ran it reads what the file then holds. It runs where the
/// device opens, before any attempt can record a host, and again at each pass while it has not
/// succeeded.
///
/// - A state is left as it is.
/// - A file that is absent is written: no host in use, and every listed pairing seen. Where none is
///   listed nothing is seen, so the first pairing is owed.
/// - A bare host identity, which an earlier build wrote, is written as that host in use when one
///   listed pairing declares it, and as none in use when none or two do; every listed pairing is
///   seen.
/// - A file that cannot be read or understood is not migrated and is not replaced: each read
///   tells its own answer, and a choice by hand mends it. Attempts stay allowed.
///
/// REMOVAL CONDITION: remove the bare identity's branch, and with it `UseRead::Old`, when the signed
/// release matrix's client ranges (`kr_client::services::matrix`, and the support window in
/// `docs/releases/support-window.md`) list no build older than the first that writes the shape in
/// `usefile`, and the words of an invalid file have shipped. A bare identity then reads as
/// invalid, which sends the person to a choice by hand. No reader of both shapes stays.
///
/// # Errors
///
/// Returns the words of the failure when the list of hosts could not be read or the file could not
/// be written, and then the file is as it was, except where the folder's flush failed after the
/// rename: the migrated file then stands.
fn migrated(pairing: &Pairing, file: &Path) -> std::result::Result<(), NotMigrated> {
    let old = match usefile::read(file) {
        UseRead::State(_) => return Ok(()),
        UseRead::Unreadable(words) | UseRead::Invalid(words) => {
            tracing::warn!(%words, "the file that keeps the host in use cannot be used");
            return Ok(());
        }
        UseRead::Old(host) => Some(host),
        UseRead::Absent => None,
    };
    let listed = pairing
        .hosts
        .list()
        .map_err(|failure| NotMigrated::ListUnread(failure.to_string()))?;
    let in_use = old.and_then(|host| only_declaring(&listed, host));
    let state = usefile::UseState {
        in_use: in_use.as_ref().map(usefile::Mark::of),
        seen: marks_of(&listed),
    };
    usefile::write(file, &state).map_err(|error| NotMigrated::NotWritten(error.to_string()))
}

/// Why the file that keeps the host in use could not be brought to the shape this build reads: each
/// cause has its own sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotMigrated {
    /// The list of paired hosts could not be read, so what the file is to hold is not known.
    ListUnread(String),
    /// The file could not be written.
    NotWritten(String),
}

impl NotMigrated {
    /// The words of the failure, which go to the log.
    #[must_use]
    pub fn words(&self) -> &str {
        match self {
            Self::ListUnread(words) | Self::NotWritten(words) => words,
        }
    }

    /// What an attempt is refused with while the file is not on disk.
    fn refusal(&self) -> CommandError {
        match self {
            Self::ListUnread(words) => CommandError::local_failure(format!(
                "this computer could not read its list of computers: {words}"
            )),
            Self::NotWritten(words) => unsaved(words),
        }
    }
}

/// What a write of the file that keeps the host in use is for. A write that fails says which in its
/// sentence: only a choice is kept, and a stop or a forget makes none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UseWrite {
    /// A host is chosen.
    Choice,
    /// The pairings seen are brought up to date, and the choice stays as it is.
    Seen,
    /// The pairing of an attempt that the person stopped is marked as seen.
    Stop,
    /// A host is forgotten.
    Forget,
}

impl UseWrite {
    /// The refusal for a write that failed with `error`, before or after its rename. It says that
    /// the act did not finish, and says nothing of what the file holds: the settle step reads that.
    /// A choice and a forget can be tried again. A stop promises no retry: the page offers no stop
    /// once the view is idle. Where the cause is the file's own size limit, no retry mends it, and
    /// the sentence says the limit. What the system said goes to the log.
    fn failed(self, error: &std::io::Error) -> CommandError {
        tracing::warn!(%error, "a write of the file that keeps the host in use did not finish");
        if error.kind() == std::io::ErrorKind::FileTooLarge {
            return CommandError::too_large(
                "this computer's saved choices have reached the size limit of the file that keeps them",
            );
        }
        CommandError::local_failure(match self {
            Self::Choice => "this computer did not finish saving its choice of host: try again",
            Self::Seen => "this computer did not finish saving which pairings it has seen",
            Self::Stop => "this computer did not finish saving that the pairing was stopped",
            Self::Forget => "this computer did not finish forgetting the host: try again",
        })
    }
}

/// What the records show after the removal ran.
#[derive(Debug)]
pub enum Removal {
    /// The record is absent. The folder flush may still have failed.
    Gone(Option<CommandError>),
    /// The records could not be read after the write failed.
    Unknown(CommandError),
}

/// How a forget that did not come to proof failed, as the act itself tells it: a failure or a
/// refusal of the forget, one of its unproved removal among them.
#[derive(Debug)]
pub enum ForgetFailure {
    /// What the act answered.
    Failed(CommandError),
}

impl ForgetFailure {
    /// The error that the act answered, for the log.
    #[must_use]
    pub const fn error(&self) -> &CommandError {
        match self {
            Self::Failed(error) => error,
        }
    }
}

impl From<CommandError> for ForgetFailure {
    fn from(error: CommandError) -> Self {
        Self::Failed(error)
    }
}

/// Runs the work it is given once, under a lock that the application holds.
type Gate = Box<dyn Fn(&mut dyn FnMut()) + Send + Sync>;

/// What an attempt's clear came to, as a stop tells it: a clear whose removal ran and whose proof
/// failed, after a stop that is not protected, leaves a stop that is not proved. A clear whose
/// removal did not run is refused, as the error it was, protected or not.
fn cleared(result: std::result::Result<(), ClearFailure>, protected: bool) -> Ended {
    match result {
        Ok(()) => Ended::Cleared,
        Err(clear) if clear.removed && !protected => Ended::NotProved(failed(&clear.failure)),
        Err(clear) => Ended::Refused(failed(&clear.failure)),
    }
}

/// What an attempt is refused with while the file that keeps the host in use is not on disk.
fn unsaved(words: &str) -> CommandError {
    CommandError::local_failure(format!(
        "this computer could not save its settings: {words}"
    ))
}

/// What the reader of the release matrix tells at the end of each read.
fn seen(seen: &Seen) {
    tracing::debug!(observed = ?seen.observed, "the release matrix was read");
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// This device as it pairs with hosts. A phone offers to show quiet items, so a host lists them to
/// it; a desktop declares nothing of the kind, and so does the command line.
#[must_use]
pub fn candidate_for(
    keys: kr_crypto::keys::DeviceKeys,
    name: kr_protocol::pairing::DeviceName,
    platform: kr_protocol::pairing::DevicePlatform,
    build: BuildId,
) -> Candidate {
    use kr_protocol::pairing::DevicePlatform;

    let candidate = Candidate::new(keys, name, platform, build);
    match platform {
        DevicePlatform::Ios | DevicePlatform::Android => candidate.offering_question_items(),
        DevicePlatform::Macos | DevicePlatform::Windows | DevicePlatform::Linux => candidate,
    }
}

/// A local failure worded as the client's own `Display` words `failure`, with none of its members.
fn failed(failure: &PairingFailure) -> CommandError {
    CommandError::local_failure(failure.to_string())
}

/// What a test puts a computer's own way of reaching a host behind: it is handed that way and the
/// pool that way stands on, and returns the one the device uses. The pool is for a wrapper that
/// observes it; a wrapper never replaces it.
pub type LinkWrap =
    Box<dyn FnOnce(Arc<dyn HostLink>, Arc<EndpointPool>) -> Arc<dyn HostLink> + Send>;

/// What a device is made of besides its records: where its secrets live, the name it offers a host,
/// how it opens a room, where its endpoints bind and the clock it counts on. The product's come
/// from the platform ([`Parts::platform`]); a test gives its own.
pub struct Parts {
    /// The store this computer's keys and its budget's key live in.
    pub secrets: Arc<dyn SecretStore>,
    /// The name it offers a host when it pairs ([`this_computer`] makes the product's).
    pub name: DeviceName,
    /// How it opens a room.
    pub room: Arc<dyn CandidateRoom>,
    /// The address its endpoints bind to, when not every interface.
    pub bind: Option<SocketAddr>,
    /// The clock its attempts are measured on.
    pub clock: Arc<dyn PairingClock + Send + Sync>,
    /// What this computer's own way of reaching a host is put behind, when it is put behind
    /// anything: a test holds or refuses the connections it is asked for.
    pub link: Option<LinkWrap>,
    /// The managed service this computer asks for an admission to reach a host through one of the
    /// service's relays before it has paired with it, when it asks any.
    pub managed: Option<ManagedService>,
    /// What gives a host the membership lease this computer's grant on it needs, on every
    /// connection it makes to it as a paired device, when it has any such grant to hold.
    pub leases: Option<LeaseDesk>,
}

/// The managed service a device asks to admit it through a relay, and how it reaches it.
#[derive(Clone)]
pub struct ManagedService {
    /// The origin the service answers as, which is also the origin its relays are named under.
    pub origin: kr_protocol::service::GatewayOrigin,
    /// How this computer reaches it.
    pub http: Arc<dyn ServiceHttp>,
    /// The keys the service's release matrix is verified against. With none, no matrix is read and
    /// no gate stands.
    pub pins: Option<Pins>,
    /// What a test runs at each dial that names one of the service's relays, after the cache has
    /// looked at the release gate and after the task that asks is spawned. A test on a runtime of
    /// one thread holds that task back by not yielding, so the request is sent after the hook ends.
    #[cfg(feature = "testing")]
    pub after_the_look: Option<AfterTheLook>,
}

/// What a test runs after the admission cache has looked at a dial, given the candidate the dial
/// was made with.
#[cfg(feature = "testing")]
pub type AfterTheLook = Arc<
    dyn Fn(kr_protocol::scalars::EndpointKey) -> std::pin::Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// The keys the release matrix is verified against for this build. A build with the testing seams
/// holds none, so it never reads the production matrix and never gates its own admissions by a
/// version no tier lists; every other build holds the production keys.
#[must_use]
pub fn pins_for(testing_seams: bool) -> Option<Pins> {
    if testing_seams {
        None
    } else {
        Some(Pins::production())
    }
}

impl Parts {
    /// This computer's own parts: `secrets`, the application's one secure store
    /// (`companion_platform::secrets::open`, the same store the account keeps its tokens in);
    /// `name`, the one it offers a host; the pairing service over the platform's TLS verifier;
    /// endpoints on every interface; and `clock`, this boot's.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the TLS verifier cannot be set.
    pub fn platform(
        secrets: Arc<dyn SecretStore>,
        name: DeviceName,
        clock: DeviceClock,
    ) -> Result<Self> {
        let room = RoomConnector::platform().map_err(|error| {
            CommandError::local_failure(format!(
                "the pairing service's TLS could not be set: {error}"
            ))
        })?;
        let origin =
            kr_protocol::service::GatewayOrigin::new(kr_client::services::account::ACCOUNT_ORIGIN)
                .map_err(|error| CommandError::local_failure(error.to_string()))?;
        let http = kr_client::services::HttpService::with(
            origin.clone(),
            kr_client::services::HttpDeadlines::default(),
            kr_client::services::managed_response_limits(),
        )
        .map_err(|error| {
            CommandError::local_failure(format!(
                "this computer cannot reach the managed service: {error}"
            ))
        })?;
        Ok(Self {
            secrets,
            name,
            room: Arc::new(room),
            bind: None,
            clock: Arc::new(clock),
            link: None,
            managed: Some(ManagedService {
                origin,
                http: Arc::new(http),
                pins: pins_for(cfg!(feature = "testing")),
                #[cfg(feature = "testing")]
                after_the_look: None,
            }),
            leases: None,
        })
    }
}

impl Device {
    /// This computer as a device made of `parts`, with its records under `data`.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the secret store, the budget or the records cannot be opened.
    pub fn with(
        data: &Path,
        parts: Parts,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        let identity = DeviceIdentity::in_store(parts.secrets, parts.name)?;
        let budget = DurableClientBudgetStore::open(
            data.join(BUDGET_DIRECTORY),
            Arc::clone(&identity.secrets),
            identity::SCOPE,
        )
        .map_err(|error| {
            CommandError::local_failure(format!("the attempt budget could not be opened: {error}"))
        })?;
        let hosts =
            PairedHosts::open(data.join(HOSTS_DIRECTORY)).map_err(|failure| failed(&failure))?;
        let pool = EndpointPool::new(identity.keys.transport.clone());
        let pool = match parts.bind {
            Some(address) => pool.bound_to(address),
            None => pool,
        };
        let pool = Arc::new(pool);
        let build = BuildId::new(format!("kalareach-companion/{}", env!("CARGO_PKG_VERSION")))
            .map_err(|error| CommandError::local_failure(error.to_string()))?;
        let matrix = parts.managed.as_ref().and_then(|managed| {
            managed.pins.clone().map(|pins| {
                MatrixReader::new(
                    kr_client::services::matrix::reader::Parts {
                        origin: managed.origin.clone(),
                        http: Arc::clone(&managed.http),
                        pins,
                        build: PACKAGE_VERSION,
                        relay_only: false,
                        pace: Arc::new(RealPace),
                        seen: Arc::new(seen),
                    },
                    &data.join(RELEASE_MATRIX_DIRECTORY),
                )
            })
        });
        let reach = parts
            .managed
            .as_ref()
            .map(|managed| (managed.origin.clone(), Arc::clone(&managed.http)));
        let pairing = Pairing {
            candidate: candidate_for(
                identity.keys.clone(),
                identity.name.clone(),
                identity.platform,
                build,
            ),
            budget: Arc::new(budget),
            clock: parts.clock,
            room: parts.room,
            link: {
                let link = IrohLink::new(Arc::clone(&pool));
                // A relay of the managed service carries a pairing only for a device it has been
                // told to admit, so this computer asks it as it dials; a relay of any other
                // service is never named to it.
                let link = match parts.managed {
                    Some(managed) => {
                        let signer = Arc::new(crate::recovery::DeviceSigner::new(
                            identity.keys.authorisation.clone(),
                        ));
                        // One gate, in two places: the cache looks at it before it asks, and the
                        // request looks at it again, which catches a skew found in between.
                        let gate = matrix.as_ref().map(MatrixReader::gate);
                        let admit = ManagedPairingAdmission::new(
                            managed.origin.clone(),
                            managed.http,
                            signer,
                        );
                        let admit = match &gate {
                            Some(gate) => admit.gated_by(Arc::clone(gate)),
                            None => admit,
                        };
                        let admissions =
                            PairingAdmissions::new(Arc::new(admit), &managed.origin)
                                .map_err(|error| CommandError::local_failure(error.to_string()))?;
                        let admissions = match gate {
                            Some(gate) => admissions.gated_by(gate),
                            None => admissions,
                        };
                        #[cfg(feature = "testing")]
                        let admissions = match managed.after_the_look {
                            Some(hook) => {
                                admissions.after_the_locked_step(move |candidate| hook(candidate))
                            }
                            None => admissions,
                        };
                        link.admitted_by(Arc::new(admissions))
                    }
                    None => link,
                };
                // A host whose grant answers to an organisation is given the lease it needs before
                // it is asked anything else on a connection, the pairing's own included.
                let link = match &parts.leases {
                    Some(leases) => link.presenting_membership(Arc::new(leases.clone())),
                    None => link,
                };
                let own: Arc<dyn HostLink> = Arc::new(link);
                let own = match parts.link {
                    Some(behind) => behind(own, Arc::clone(&pool)),
                    None => own,
                };
                // Every dial to a paired host takes a place from one budget first, whatever is
                // between this application and the host.
                crate::places::Budgeted::over(own, crate::places::budget())
            },
            hosts: Arc::new(hosts),
        };
        let origin_file = data.join("pairing-origin");
        let use_file = data.join("command-host");
        // Before the device can be reached, so before any attempt can record a host. A failure
        // leaves the device unmigrated: each attempt is refused until a later try puts the file on
        // disk. The open sets no memory of the host in use: the first settle does.
        let unmigrated = match migrated(&pairing, &use_file) {
            Ok(()) => None,
            Err(error) => {
                tracing::error!(words = %error.words(), "the file that keeps the host in use could not be brought up to date");
                Some(error)
            }
        };
        let origin = std::fs::read_to_string(&origin_file)
            .ok()
            .and_then(|text| RendezvousOrigin::new(text.trim()).ok())
            .unwrap_or_else(default_rendezvous_origin);
        Ok(Arc::new(Self {
            identity,
            pairing: Arc::new(pairing),
            origin_file,
            origin: Mutex::new(origin),
            held: Mutex::new(None),
            intake: Mutex::new(Intaking::default()),
            intake_number: watch::channel(0).0,
            sources: Mutex::new(Sources::default()),
            running: Mutex::new(Running::default()),
            #[cfg(feature = "testing")]
            forget_wait: Mutex::new(FORGET_WAITS_FOR_ATTEMPT),
            progress: watch::channel(AttemptState::Idle).0,
            contact: Mutex::new(BTreeMap::new()),
            in_use: Mutex::new(InUse::Unknown(NOT_SETTLED.to_owned())),
            shown: Mutex::new(None),
            #[cfg(feature = "testing")]
            publication_waits: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            views_built: std::sync::atomic::AtomicUsize::new(0),
            use_file,
            unmigrated: Mutex::new(unmigrated),
            gate: OnceLock::new(),
            leases: parts.leases,
            matrix,
            reach,
            listed_computers: Mutex::new(None),
            changed: Box::new(changed),
        }))
    }

    /// Starts telling the page about every change of the attempt, takes up an attempt that was
    /// waiting for its owner when this computer last ran, and ends one whose stop had been marked
    /// without taking it up: a stop that ended before its mark leaves an attempt that is taken up
    /// again.
    pub fn start(self: &Arc<Self>) {
        let mut shown = self.progress.subscribe();
        let device = Arc::downgrade(self);
        tauri::async_runtime::spawn(async move {
            while shown.changed().await.is_ok() {
                match device.upgrade() {
                    Some(device) => (device.changed)(),
                    None => return,
                }
            }
        });
        if self.matrix.is_some() {
            // The reader reads at once and nothing here waits for it. It follows this device
            // through a weak handle, so a device that is dropped ends the reader's task.
            let device = Arc::downgrade(self);
            tauri::async_runtime::spawn(async move {
                if let Some(device) = device.upgrade()
                    && let Some(matrix) = &device.matrix
                {
                    let weak = Arc::downgrade(&device);
                    matrix.run(move || {
                        weak.upgrade()
                            .map(|device| Wall::new(kr_ipc::now_ms().get(), device))
                    });
                }
            });
        }
        match self.pairing.hosts.resumable_attempt() {
            Resumable::Attempt(attempt) => {
                let _ = self.run(|pairing, progress| async move {
                    let _ = pairing.resume(*attempt, &progress).await;
                });
            }
            Resumable::Stopped => self.end_stopped_at_launch(),
            Resumable::Nothing => {}
        }
    }

    /// The reader of the signed release matrix, for a test that waits for a read to end.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn matrix(&self) -> Option<&MatrixReader> {
        self.matrix.as_ref()
    }

    /// Reads the release matrix now when the copy this computer holds is due, and waits for the
    /// read.
    ///
    /// A copy is due when none of this origin is held, when another build read it, when it was read
    /// a period ago or more, and when it is dated later than the clock (a copy from another device,
    /// or a clock set back). The reader itself does not begin a read within a minute of the last,
    /// so however often this is asked, one computer makes at most one request a minute.
    pub async fn read_if_due(&self) {
        let Some(matrix) = &self.matrix else {
            return;
        };
        let now_ms = kr_ipc::now_ms().get();
        let period_ms = u64::try_from(PERIOD.as_millis()).unwrap_or(u64::MAX);
        let due = matrix.view().is_none_or(|view| {
            !view.by_this_build
                || view.fetched_at_ms > now_ms
                || now_ms - view.fetched_at_ms >= period_ms
        });
        if due {
            matrix.read(now_ms).await;
        }
    }

    /// The phone unlocked, the application came back to the front, or an attempt starts: reads the
    /// release matrix when the copy is due, on a task of its own that nothing waits for. A person
    /// who returns to the front and pairs is the moment the gate matters, and no read is promised
    /// while the application is in the background.
    pub fn resumed(self: &Arc<Self>) {
        let device = Arc::clone(self);
        tauri::async_runtime::spawn(async move { device.read_if_due().await });
    }

    /// This computer's identity.
    #[must_use]
    pub const fn identity(&self) -> &DeviceIdentity {
        &self.identity
    }

    /// The pairing client this computer runs.
    #[must_use]
    pub const fn pairing(&self) -> &Arc<Pairing> {
        &self.pairing
    }

    /// What gives a host this computer's membership lease, when it has any to give.
    #[must_use]
    pub const fn leases(&self) -> Option<&LeaseDesk> {
        self.leases.as_ref()
    }

    /// Everything the pairing screen shows. A list of hosts that could not be read and a choice
    /// that is not known are each said by a member of the view, and neither is shown as none.
    #[must_use]
    pub fn view(&self) -> PairingView {
        #[cfg(feature = "testing")]
        self.views_built
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let contact = lock(&self.contact).clone();
        let choice = lock(&self.in_use).clone();
        let in_use = choice.pairing();
        let listed = self.pairing.hosts.list();
        let hosts_known = listed.is_ok();
        let hosts = listed
            .unwrap_or_default()
            .iter()
            .rev()
            .map(|host| {
                // A host this computer keeps watch on is out of contact until a look finds it is not.
                let contact = host
                    .is_owner()
                    .then(|| contact.get(&host.host_device_id).unwrap_or(&Contact::Out));
                HostRow::of(host, in_use == Some(PairingId::of(host)), contact)
            })
            .collect();
        PairingView {
            origin: OriginView::of(&lock(&self.origin)),
            device_name: self.identity.name.as_str().to_owned(),
            state: self.progress.borrow().clone(),
            invitation: self.held_summary(),
            sources: *lock(&self.sources),
            hosts,
            hosts_known,
            in_use_known: !matches!(choice, InUse::Unknown(_)),
            in_use_settled: choice.settled(),
        }
    }

    /// Counts publications that found the lock held, and views built.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn publication_counts(&self) -> (usize, usize) {
        (
            self.publication_waits
                .load(std::sync::atomic::Ordering::SeqCst),
            self.views_built.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    /// The holder of the account's computers, made when it is first asked for, from this
    /// computer's own key, the managed service's origin and the client that reaches it.
    ///
    /// It reads the account's list and removes a row, and does nothing more with the service. The
    /// offering the first call gives stays: the account is one object for the whole run.
    ///
    /// # Errors
    ///
    /// Returns a local failure when this computer asks no managed service, or no random key can
    /// be made.
    pub fn machines(&self, offering: Arc<dyn Offering>) -> Result<Arc<Machines>> {
        let mut held = lock(&self.listed_computers);
        if let Some(machines) = &*held {
            return Ok(Arc::clone(machines));
        }
        let Some((origin, http)) = &self.reach else {
            return Err(CommandError::local_failure(
                "this computer asks no managed service",
            ));
        };
        let machines = Arc::new(Machines::over(
            origin,
            Arc::clone(http),
            self.identity.keys.authorisation.clone(),
            offering,
        )?);
        *held = Some(Arc::clone(&machines));
        Ok(machines)
    }

    /// The two names of each pairing this computer holds, which a listed computer is compared with.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the records could not be read.
    pub fn pairings(&self) -> Result<Vec<crate::machines::Pairing>> {
        Ok(self
            .pairing
            .hosts
            .list()
            .map_err(|failure| failed(&failure))?
            .iter()
            .map(crate::machines::Pairing::of)
            .collect())
    }

    fn publication_guard(&self) -> MutexGuard<'_, Option<Publication>> {
        #[cfg(feature = "testing")]
        if matches!(
            self.shown.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ) {
            self.publication_waits
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        lock(&self.shown)
    }

    /// Serialises the build, comparison and local send. The callback returns whether
    /// the emit succeeded. IPC can still lose events or deliver them out of order.
    pub fn publish_view(&self, send: impl FnOnce(PairingView) -> bool) {
        let mut shown = self.publication_guard();
        let view = self.view();
        if shown
            .as_ref()
            .is_some_and(|last| last.sent && last.view == view)
        {
            return;
        }
        let sent = send(view.clone());
        *shown = Some(Publication { view, sent });
    }

    /// A fresh read answers directly. If the latest local send failed or differs,
    /// the change hook requests publication and wakes the take-up decision.
    #[must_use]
    pub fn read_view(&self) -> PairingView {
        let view = self.view();
        let current = lock(&self.shown)
            .as_ref()
            .is_some_and(|last| last.sent && last.view == view);
        if !current {
            (self.changed)();
        }
        view
    }

    /// The known flags of the latest attempt, if the local emit succeeded.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn published_known(&self) -> Option<(bool, bool)> {
        lock(&self.shown)
            .as_ref()
            .filter(|last| last.sent)
            .map(|last| (last.view.hosts_known, last.view.in_use_known))
    }

    /// The paired host the page named by `reference`: none when the list was read and holds no
    /// host by that name.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the list of paired hosts could not be read. That says nothing
    /// of the hosts there are, so no caller reads it as no host by that name.
    pub fn host_by_reference(&self, reference: &str) -> Result<Option<PairedHost>> {
        Ok(self
            .pairing
            .hosts
            .list()
            .map_err(|failure| failed(&failure))?
            .into_iter()
            .find(|host| hosts::reference_of(host) == reference))
    }

    /// The host that the settle step last read as in use, found in the list read again now. None
    /// where the step read none, and none where the pairing it read is no longer listed.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the choice is unknown: no settle step has read the file and the
    /// list, or the last one could not. It also returns one when a host is in use and the records
    /// cannot be read now. Neither says which host is in use, so no caller reads it as none.
    pub fn host_in_use(&self) -> Result<Option<PairedHost>> {
        let id = match &*lock(&self.in_use) {
            InUse::Unknown(words) => return Err(CommandError::local_failure(words.clone())),
            InUse::Nothing => return Ok(None),
            InUse::Pairing(id) => *id,
        };
        Ok(self
            .pairing
            .hosts
            .list()
            .map_err(|failure| failed(&failure))?
            .into_iter()
            .find(|host| PairingId::of(host) == id))
    }

    /// The pairing this application remembers as in use, without a read of the records.
    #[must_use]
    pub fn remembered_in_use(&self) -> Option<PairingId> {
        lock(&self.in_use).pairing()
    }

    /// The pairing in use as this application remembers it, or, while the choice is unknown, as
    /// `state` and `listed` say, which were read together just now.
    fn pairing_in_use(
        &self,
        state: &usefile::UseState,
        listed: &[PairedHost],
    ) -> Option<PairingId> {
        match &*lock(&self.in_use) {
            InUse::Unknown(_) => state.in_use.and_then(|mark| listed_as(listed, mark)),
            known => known.pairing(),
        }
    }

    /// What the file that keeps the host in use holds now: absent, a state, a bare identity of an
    /// earlier build, unreadable or invalid.
    #[must_use]
    pub fn use_read(&self) -> UseRead {
        usefile::read(&self.use_file)
    }

    /// The settle step's read: reads the file that keeps the host in use and the list of pairings
    /// in one hold of the records' writer lock, sets what this application remembers of the host
    /// in use to what they say together, and answers whether the choice that `holding` names no
    /// longer stands. It is the only place that sets the memory, and it writes no file. The caller
    /// holds the choice gate, and ends what the answer says to end.
    ///
    /// The lock does not re-enter: nothing here calls a member of the records while it is held.
    pub fn settle(&self, holding: Holding) -> Settle {
        let mut listed = None;
        let read = self.pairing.hosts.act_if(
            |records| {
                listed = Some(match records {
                    Records::Present(hosts) => Ok(hosts.iter().map(PairingId::of).collect()),
                    Records::Absent => Ok(Vec::new()),
                    Records::Unreadable(failure) => Err(failure.to_string()),
                });
                true
            },
            || Ok(usefile::read(&self.use_file)),
        );
        let file = read
            .expect("a check that holds runs the read")
            .expect("the read answers");
        let listed: std::result::Result<Vec<PairingId>, String> = listed.expect("the check ran");
        let hosts_known = listed.is_ok();
        let answer = settle::settle(
            &file,
            &match &listed {
                Ok(ids) => Listed::Read(ids),
                Err(words) => Listed::Unread(words),
            },
            holding,
        );
        let before = self.publish(answer.memory.clone());
        if before == answer.memory {
            self.tell_a_change_of_what_is_known(&answer.memory, hosts_known);
        }
        Settle {
            seen: answer.memory,
            before,
            listed: listed.ok(),
            ends: answer.ends,
        }
    }

    /// The one setter of what this application remembers of the host in use, called by the settle
    /// step alone. It tells the page when that changes what it shows, and answers what was
    /// remembered before.
    fn publish(&self, now: InUse) -> InUse {
        let before = std::mem::replace(&mut *lock(&self.in_use), now.clone());
        if before != now {
            (self.changed)();
        }
        before
    }

    /// Compare with the last attempt here. The hook wakes another settle, so
    /// retrying a failed emit here would keep waking this decision indefinitely.
    /// Fresh reads and publications can retry the send.
    fn tell_a_change_of_what_is_known(&self, memory: &InUse, hosts_known: bool) {
        let known = Known {
            hosts: hosts_known,
            in_use: !matches!(memory, InUse::Unknown(_)),
        };
        let shown = lock(&self.shown).as_ref().map(|last| Known {
            hosts: last.view.hosts_known,
            in_use: last.view.in_use_known,
        });
        if shown != Some(known) {
            (self.changed)();
        }
    }

    /// Writes `state` as the file that keeps the host in use, only while the records still list
    /// exactly the pairings of `listed`, in that order. The check and the write are made under the
    /// records' writer lock, so no record is written between them in this process. The caller holds
    /// the choice gate, which is the file's one lock against another writer of the file, and the
    /// step that ends its act settles what the file then holds.
    ///
    /// The answer is whether it was written: `false` when the records are no longer those that
    /// were read, and then nothing is written.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the file could not be written or when the folder of the new file
    /// could not be flushed after the rename. The failure does not say which: a write that failed
    /// before its rename leaves the file as it was, and one that failed after it leaves the new
    /// file, which a power loss may take back. The settle step that ends the act reads the file
    /// and says what stands.
    pub fn write_use_if(
        &self,
        listed: &[PairedHost],
        state: &usefile::UseState,
        for_what: UseWrite,
    ) -> Result<bool> {
        let same = |hosts: &[PairedHost]| {
            hosts.len() == listed.len()
                && hosts
                    .iter()
                    .zip(listed)
                    .all(|(held, read)| PairingId::of(held) == PairingId::of(read))
        };
        let written = self.pairing.hosts.act_if(
            |records| match records {
                Records::Present(hosts) => same(hosts),
                Records::Absent => listed.is_empty(),
                Records::Unreadable(_) => false,
            },
            || usefile::write(&self.use_file, state).map_err(|failure| failure.error),
        );
        match written {
            None => Ok(false),
            Some(Err(error)) => Err(for_what.failed(&error)),
            Some(Ok(())) => Ok(true),
        }
    }

    /// Gives the device the lock that orders every write of the file that keeps the host in use:
    /// `gate` runs the work it is given under that lock. A device that is given none runs the work
    /// at once, as one does that no other writer shares a file with.
    pub fn set_gate(&self, gate: impl Fn(&mut dyn FnMut()) + Send + Sync + 'static) {
        let _ = self.gate.set(Box::new(gate));
    }

    /// Runs `work` under the lock that orders the writes of the file that keeps the host in use.
    fn under_gate<T>(&self, work: impl FnOnce() -> T) -> T {
        let mut work = Some(work);
        let mut result = None;
        let mut run = || {
            if let Some(work) = work.take() {
                result = Some(work());
            }
        };
        match self.gate.get() {
            Some(gate) => gate(&mut run),
            None => run(),
        }
        result.expect("the gate ran the work")
    }

    /// Writes what a stop sees into the pairings seen, under the choice gate, so a decision that
    /// reads the records never takes a pairing that was stopped. What is seen is the union of three
    /// sets, and nothing is written when they are empty or seen already:
    ///
    /// - the listed pairings of the host that `first` names, the key of the attempt that the first
    ///   call of the stop found: the file may be gone by the second call, and the task may have
    ///   recorded a pairing of that host before it cleared it;
    /// - the listed pairing of the attempt that `second` names, found by its host and endpoint,
    ///   where an attempt of that key stands now;
    /// - every listed pairing where `every` says that a read could not be read, since no key names
    ///   the pairing of a file that cannot be read.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the attempt, the list or the file could not be read, or the file
    /// could not be written. The stop then does not clear the attempt file.
    fn see_stop(
        &self,
        first: Option<&AttemptKey>,
        second: Option<&AttemptKey>,
        every: bool,
    ) -> Result<()> {
        self.under_gate(|| {
            let listed = self
                .pairing
                .hosts
                .list()
                .map_err(|failure| failed(&failure))?;
            let mut named = BTreeSet::new();
            if every {
                named.extend(marks_of(&listed));
            }
            if let Some(key) = first {
                named.extend(
                    listed
                        .iter()
                        .filter(|each| each.host_device_id == key.host_device_id)
                        .map(|each| usefile::Mark::of(&PairingId::of(each))),
                );
            }
            if let Some(key) = second {
                match self.pairing.hosts.waiting_attempt() {
                    Ok(Some(attempt)) if attempt.key() == *key => named.extend(
                        listed
                            .iter()
                            .filter(|each| {
                                each.host_device_id == attempt.host_device_id
                                    && each.host_endpoint_id == attempt.host_endpoint_id
                            })
                            .map(|each| usefile::Mark::of(&PairingId::of(each))),
                    ),
                    Ok(_) => {}
                    Err(failure) => return Err(failed(&failure)),
                }
            }
            if named.is_empty() {
                return Ok(());
            }
            self.see_marks(&listed, named)
        })
    }

    /// Adds `named` to the pairings seen that the file holds, with the choice gate held and `listed`
    /// read under it, and writes the file when that changes it.
    fn see_marks(&self, listed: &[PairedHost], named: BTreeSet<usefile::Mark>) -> Result<()> {
        // A file of the earlier form is brought to the shape this build reads first, so the
        // choice it holds stays and every listed pairing is seen; the stop is applied to that.
        let mut read = usefile::read(&self.use_file);
        if matches!(read, UseRead::Old(_)) {
            self.migrate_now().map_err(|error| error.refusal())?;
            read = usefile::read(&self.use_file);
        }
        // A damaged file is replaced as an absent one is made: nothing in use and every listed
        // pairing seen, so no pairing that the person did not choose is owed afterwards.
        let mut replaces = false;
        let mut state = match read {
            UseRead::State(state) => state,
            UseRead::Absent => usefile::UseState {
                in_use: None,
                seen: marks_of(listed),
            },
            UseRead::Old(_) => {
                return Err(unsaved(
                    "the saved choice of host is still of an earlier shape",
                ));
            }
            UseRead::Invalid(words) => {
                tracing::warn!(
                    %words,
                    "the file that keeps the host in use is replaced: no host is in use and every listed pairing is seen"
                );
                replaces = true;
                usefile::UseState {
                    in_use: None,
                    seen: marks_of(listed),
                }
            }
            UseRead::Unreadable(words) => {
                return Err(CommandError::local_failure(format!(
                    "this computer could not read its saved choice of host: {words}"
                )));
            }
        };
        let before = state.seen.len();
        state.seen.extend(named);
        if state.seen.len() == before && !replaces {
            // Nothing is written, but an earlier write of these pairings may have renamed the file
            // into place and failed to flush its folder: the file is proved durable before the
            // attempt can be cleared on the strength of it.
            return usefile::flush_folder(&self.use_file)
                .map_err(|error| UseWrite::Stop.failed(&error));
        }
        if self.write_use_if(listed, &state, UseWrite::Stop)? {
            Ok(())
        } else {
            Err(CommandError::refused(
                "the list of computers changed while the attempt was stopped",
            ))
        }
    }

    /// Tries again to bring the file that keeps the host in use to the shape this build reads, when
    /// the device opened without it, and when the file is now of the earlier form: a file that could
    /// not be read at the open and can be read in that form later is migrated here, so the choice
    /// does not stay unknown until a person acts. Nothing happens otherwise.
    ///
    /// # Errors
    ///
    /// Returns why the file is not on disk, the list of hosts that could not be read or the file that
    /// could not be written, and then an attempt stays refused.
    pub fn migrate(&self) -> std::result::Result<(), NotMigrated> {
        if lock(&self.unmigrated).is_none()
            && !matches!(usefile::read(&self.use_file), UseRead::Old(_))
        {
            return Ok(());
        }
        self.migrate_now()
    }

    /// Brings the file to the shape this build reads, whether or not the device opened without it:
    /// a stop that finds a file of the earlier shape does this before it writes.
    ///
    /// # Errors
    ///
    /// Returns why the file is not on disk, as [`Self::migrate`] does.
    fn migrate_now(&self) -> std::result::Result<(), NotMigrated> {
        let mut unmigrated = lock(&self.unmigrated);
        match migrated(&self.pairing, &self.use_file) {
            Ok(()) => {
                *unmigrated = None;
                drop(unmigrated);
                (self.changed)();
                Ok(())
            }
            Err(error) => {
                *unmigrated = Some(error.clone());
                Err(error)
            }
        }
    }

    /// Records that this application's commands go to `host`, and keeps it for the next run.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the choice did not finish: the write failed before its rename,
    /// and the file is as it was, or after it, and the new file stands and a power loss may take it
    /// back. The failure does not say which, and the earlier file is not written again; the settle
    /// step that ends the act reads the file and says what stands.
    pub fn use_host(&self, host: &PairedHost) -> Result<()> {
        let id = PairingId::of(host);
        // The pairings seen so far stay seen, and every listed pairing joins them: a choice in
        // force is never replaced by a pairing that was owed. A file that cannot be used is
        // replaced, which is its repair.
        let mut state = match usefile::read(&self.use_file) {
            UseRead::State(state) => state,
            _ => usefile::UseState::default(),
        };
        let listed = self
            .pairing
            .hosts
            .list()
            .map_err(|failure| failed(&failure))?;
        state.in_use = Some(usefile::Mark::of(&id));
        state.seen.extend(
            listed
                .iter()
                .map(|each| usefile::Mark::of(&PairingId::of(each))),
        );
        let written = usefile::write(&self.use_file, &state);
        if let Err(failure) = &written
            && !failure.in_place
        {
            return Err(UseWrite::Choice.failed(&failure.error));
        }
        // The file is a state on disk now, which is all that a migration makes of it. What the
        // device remembers follows it at the settle step that ends the act.
        *lock(&self.unmigrated) = None;
        (self.changed)();
        written.map_err(|failure| UseWrite::Choice.failed(&failure.error))
    }

    /// Whether this computer holds a record of being paired with `host`.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the records could not be read.
    pub fn is_paired_with(&self, host: DeviceId) -> Result<bool> {
        Ok(self.paired_as(host)?.is_some())
    }

    /// Every host this computer is paired with, in the order the records keep them.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the records could not be read. That says nothing of the hosts
    /// there are, so no caller reads it as an empty list.
    pub fn paired_hosts(&self) -> Result<Vec<PairedHost>> {
        self.pairing
            .hosts
            .list()
            .map_err(|failure| failed(&failure))
    }

    /// The identity the host `host` gave this device in the pairing this computer holds with it, if
    /// it holds one. A host that is paired again gives the device another.
    ///
    /// # Errors
    ///
    /// Returns a local failure when the records could not be read.
    pub fn paired_as(&self, host: DeviceId) -> Result<Option<DeviceId>> {
        Ok(self
            .pairing
            .hosts
            .list()
            .map_err(|failure| failed(&failure))?
            .iter()
            .find(|each| each.host_device_id == host)
            .map(|each| each.device_id))
    }

    /// Forgets a paired host: this computer's record of it goes, and with it the choice of it.
    ///
    /// A local action that reaches nothing, so it works for a host that no longer answers this
    /// computer, one that revoked it among them. The host keeps whatever it holds of this device;
    /// that is the host's to remove.
    ///
    /// The file that keeps the host in use is written FIRST, with no host in use when this one was,
    /// and with every listed pairing seen when this one was in use or had not been seen, so a
    /// pairing that was owed is not taken in its place. Then the record goes, and with it the
    /// waiting attempt that names the host, in one hold of the records' writer lock, so a later
    /// start does not resume an attempt that brings the record back. The file is not written again
    /// when the records have changed: it keeps the digest of each forgotten pairing in `seen`, so a
    /// host that gives the same identities again is not taken by itself, and the person picks it. A
    /// new pairing has identities of its own, and is owed.
    ///
    /// A write of the records can report a failure after the record is gone, as one does whose
    /// last step, making the rename durable, fails. The answer to that is a failure that comes with
    /// the clean-up done (this computer's contact and lease for the host): what the settle step
    /// reads of the list after the act says whether the host is listed, and the sentence for the
    /// person follows that read.
    ///
    /// The caller holds the choice gate, which is the file's one lock against another writer.
    ///
    /// Reports separately whether the host is absent and whether that change is durable.
    ///
    /// # Errors
    ///
    /// Returns [`ForgetFailure::Failed`] when the file could not be read or written or the records
    /// could not be changed. Then no clean-up ran. The failure does not say whether the host is
    /// listed, and the first write is not taken back: where it was made, the file stands as it left
    /// it, with no host in use where the host was. Where the file held the state already and only
    /// the flush of its folder failed, no change was tried. The settle step that ends the act reads
    /// the list.
    pub fn forget_host(&self, original: PairingId) -> std::result::Result<Removal, ForgetFailure> {
        let host = original.host_device_id;
        let listed = self
            .pairing
            .hosts
            .list()
            .map_err(|failure| failed(&failure))?;
        let target = listed
            .iter()
            .find(|each| each.host_device_id == host)
            .map(PairingId::of);
        if target != Some(original) {
            return Err(CommandError::refused(
                "this computer's pairing with that host changed: try again",
            )
            .into());
        }
        let (before, readable) = match usefile::read(&self.use_file) {
            UseRead::State(state) => (state, true),
            UseRead::Absent => (
                usefile::UseState {
                    in_use: None,
                    seen: marks_of(&listed),
                },
                false,
            ),
            // A choice by hand mends a file that cannot be understood, and so does this.
            UseRead::Invalid(_) | UseRead::Old(_) => (usefile::UseState::default(), false),
            UseRead::Unreadable(words) => {
                return Err(CommandError::local_failure(format!(
                    "this computer could not read its saved choice of host: {words}"
                ))
                .into());
            }
        };
        let cached = self.pairing_in_use(&before, &listed);
        let was_in_use = cached.is_some_and(|id| id.host_device_id == host)
            || before.in_use == Some(usefile::Mark::of(&original));
        let mut first = before.clone();
        if was_in_use {
            first.in_use = None;
        }
        if was_in_use || !before.seen.contains(&usefile::Mark::of(&original)) {
            first.seen.extend(marks_of(&listed));
        }
        let mut refusal = None;
        if readable && first == before {
            // The file holds this state already, and an earlier write of it may have renamed it into
            // place and failed to flush its folder: the folder is flushed before the records'
            // change relies on the file, as the stop's step does.
            if let Err(error) = usefile::flush_folder(&self.use_file) {
                tracing::warn!(%error, "the folder of the file that keeps the host in use could not be flushed");
                refusal = Some(ForgetFailure::Failed(CommandError::local_failure(
                    "the file that keeps the host in use held its state already, and its folder could not be flushed",
                )));
            }
        } else {
            match self.write_use_if(&listed, &first, UseWrite::Forget) {
                Ok(true) => {}
                Ok(false) => {
                    return Err(CommandError::refused(
                        "the list of computers changed while this one was forgotten: try again",
                    )
                    .into());
                }
                Err(failure) => refusal = Some(failure.into()),
            }
        }
        if let Some(refusal) = refusal {
            return Err(refusal);
        }
        let removal = match self.pairing.hosts.forget_if(host, original.device_id) {
            Ok(ForgetOutcome::Gone { write_error, .. }) => {
                Removal::Gone(write_error.map(|error| {
                    CommandError::local_failure(format!(
                        "the removal of the host could not be proved durable: {error}"
                    ))
                }))
            }
            Ok(ForgetOutcome::Changed) => {
                return Err(CommandError::refused(
                    "this computer's pairing with that host changed: try again",
                )
                .into());
            }
            Ok(ForgetOutcome::Unproved { error, .. }) => Removal::Unknown(failed(&error)),
            Ok(ForgetOutcome::Kept { error, .. } | ForgetOutcome::Unprotected { error, .. })
            | Err(error) => return Err(failed(&error).into()),
        };
        lock(&self.contact).remove(&host);
        // A lease kept for a host this computer forgot is not one a later pairing with it may reuse.
        if let Some(leases) = &self.leases {
            leases.forget(host);
        }
        (self.changed)();
        Ok(removal)
    }

    /// The hosts this computer is an owner of.
    ///
    /// # Errors
    ///
    /// Returns why the list of paired hosts could not be read, which says nothing about which hosts
    /// there are.
    pub fn read_owner_hosts(&self) -> std::result::Result<Vec<PairedHost>, PairingFailure> {
        Ok(self
            .pairing
            .hosts
            .list()?
            .into_iter()
            .filter(PairedHost::is_owner)
            .collect())
    }

    /// Records how this computer found its contact with the host `host`.
    pub fn set_contact(&self, host: DeviceId, found: Contact) {
        let before = lock(&self.contact).insert(host, found.clone());
        if before != Some(found) {
            (self.changed)();
        }
    }

    /// Changes the origin codes go through. What a person types is trimmed of surrounding space
    /// and one trailing `/`, and then must be a canonical origin.
    ///
    /// # Errors
    ///
    /// Returns `INVALID_ARGUMENT` for anything that is not an HTTPS origin, and a refusal while an
    /// attempt runs, because the origin is part of what a code is proved against.
    pub fn set_origin(&self, typed: &str) -> Result<OriginView> {
        if let Some(refusal) = self.refusal("the service cannot change while an attempt is running")
        {
            return Err(refusal);
        }
        let trimmed = typed.trim();
        let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
        let origin = RendezvousOrigin::new(trimmed).map_err(|error| {
            CommandError::invalid(format!(
                "that is not a service this device can use: {error}"
            ))
        })?;
        let _ = std::fs::write(&self.origin_file, origin.as_str());
        *lock(&self.origin) = origin.clone();
        (self.changed)();
        Ok(OriginView::of(&origin))
    }

    /// Starts pairing with a code a person typed, through the origin this computer uses.
    ///
    /// # Errors
    ///
    /// Returns `INVALID_ARGUMENT` for text that is not ten characters of the pairing alphabet, and
    /// a refusal while another attempt runs.
    pub fn start_code(self: &Arc<Self>, typed: &str) -> Result<()> {
        let code = EnteredCode::parse(typed).map_err(|_| {
            CommandError::invalid("a code has ten characters, and never contains 0, O, I or l")
        })?;
        let origin = lock(&self.origin).clone();
        self.run(move |pairing, progress| async move {
            let _ = pairing.pair_by_code(&origin, &code, &progress).await;
        })
    }

    /// Reads text taken from the pasteboard as an invitation, against the origin this computer
    /// uses.
    ///
    /// # Errors
    ///
    /// Returns how the text failed to be an invitation.
    pub fn read(&self, text: &str) -> std::result::Result<Invitation, PairingFailure> {
        let configured = lock(&self.origin).clone();
        read_invitation(text, &configured)
    }

    /// Begins taking an invitation in. Any intake still waiting is void from now on, and holds
    /// nothing when its text arrives. The invitation already held is let go of: a person has one
    /// in hand at a time, so closing the scanner or the picker leaves none rather than the one
    /// before it.
    pub fn begin_intake(&self) -> Intake {
        let mut intaking = lock(&self.intake);
        intaking.number += 1;
        intaking.read = false;
        let intake = Intake(intaking.number);
        self.intake_number.send_replace(intaking.number);
        let let_go = lock(&self.held).take().is_some();
        drop(intaking);
        if let_go {
            (self.changed)();
        }
        intake
    }

    /// Whether `intake` is still the one under way: nothing newer, no stop and no attempt has
    /// voided it.
    #[must_use]
    pub fn owns(&self, intake: Intake) -> bool {
        lock(&self.intake).number == intake.0
    }

    /// Says that `intake` has read its text, when it is still the one under way.
    pub fn mark_read(&self, intake: Intake) {
        let mut intaking = lock(&self.intake);
        if intaking.number == intake.0 {
            intaking.read = true;
        }
    }

    /// Voids the intake under way, when there is one.
    pub fn void_intakes(&self) {
        let mut intaking = lock(&self.intake);
        intaking.number += 1;
        self.intake_number.send_replace(intaking.number);
    }

    /// Answers once `intake` is no longer the one under way: a newer intake, a stop, an attempt's
    /// start or the application's leaving the front voided it. A wait that holds what the intake
    /// read ends on this, and lets go of it, instead of keeping it until a person answers.
    pub async fn voided(&self, intake: Intake) {
        let mut changes = self.intake_number.subscribe();
        loop {
            if !self.owns(intake) {
                return;
            }
            if changes.changed().await.is_err() {
                return;
            }
        }
    }

    /// The application stopped being in front. What was read and is not used yet is let go of: the
    /// invitation held for the person, and an intake that has read its text and waits for the
    /// answer to the alert, which then holds nothing. An intake still waiting for the scanner or
    /// the picker is left to that reader, which ends itself when the application leaves; a
    /// question the system asks, such as the camera's, also stops the application being in front,
    /// and must not end the scan it is asked for.
    pub fn suspend(&self) {
        let mut intaking = lock(&self.intake);
        if intaking.read {
            intaking.number += 1;
            intaking.read = false;
            self.intake_number.send_replace(intaking.number);
        }
        let let_go = lock(&self.held).take().is_some();
        drop(intaking);
        if let_go {
            (self.changed)();
        }
    }

    /// Holds `invitation` for `intake`, when it is still the intake under way, and drops it when
    /// [`HELD_FOR`] has passed. The answer is `None` when a newer intake, a stop or an attempt's
    /// start voided it first.
    #[must_use]
    pub fn hold_for(
        self: &Arc<Self>,
        intake: Intake,
        invitation: Invitation,
    ) -> Option<InvitationSummary> {
        // The check and the holding are one step under the intake's lock, so a stop that voids the
        // intake is either before both or after both.
        let intaking = lock(&self.intake);
        if intaking.number != intake.0 {
            return None;
        }
        let summary = invitation.summary();
        *lock(&self.held) = Some(Held {
            invitation,
            read_at: Instant::now(),
            read_wall: std::time::SystemTime::now(),
        });
        drop(intaking);
        // The invitation leaves when its time is up, whether or not anything looks at it again.
        let device = Arc::downgrade(self);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(HELD_FOR).await;
            if let Some(device) = device.upgrade() {
                let dropped = {
                    let mut held = lock(&device.held);
                    let stale = held.as_ref().is_some_and(Held::is_stale);
                    if stale {
                        *held = None;
                    }
                    stale
                };
                if dropped {
                    (device.changed)();
                }
            }
        });
        (self.changed)();
        Some(summary)
    }

    /// Records where this device reads a code from, and tells the page.
    pub fn set_sources(&self, sources: Sources) {
        *lock(&self.sources) = sources;
        (self.changed)();
    }

    /// Starts pairing with the invitation held from the pasteboard. A forget that begins between
    /// this check and the task's start refuses the start after the invitation was taken, and the
    /// person gives the invitation again.
    ///
    /// # Errors
    ///
    /// Returns a refusal when no invitation is held, it is too old, or another attempt runs.
    pub fn start_held(self: &Arc<Self>) -> Result<()> {
        if let Some(refusal) = self.refusal("an attempt is already running") {
            return Err(refusal);
        }
        // Before the held invitation is taken, so a refused start does not cost the person it.
        if let Some(refusal) = self.unsaved_refusal() {
            return Err(refusal);
        }
        let held = lock(&self.held)
            .take()
            .filter(|held| !held.is_stale())
            .ok_or_else(|| CommandError::refused("no invitation is waiting to be used"))?;
        match held.invitation {
            Invitation::Code(code) => self.run(move |pairing, progress| async move {
                let _ = pairing
                    .pair_by_code(&code.origin, &code.code, &progress)
                    .await;
            }),
            Invitation::Direct(payload) => self.run(move |pairing, progress| async move {
                let _ = pairing.pair_directly(&payload, &progress).await;
            }),
        }
    }

    /// Ends the attempt on this computer, drops a held invitation, and returns the screen to its
    /// start. A host keeps its side of an attempt until it expires or its owner declines it.
    ///
    /// The first stop takes the attempt's task, aborts it and hands it to one owner, which ends the
    /// attempt and tells its outcome; a stop only waits for that outcome, and holds no worker while
    /// it waits. There is no time bound: an abort acts only when the task yields, so a task inside a
    /// blocking call ends only when that call returns, and the stop does not answer before. A stop
    /// whose caller gives up its wait changes nothing; a second stop joins the owner. A start, and a
    /// change of the service, are refused from the first step of a stop until the owner has cleared
    /// what the attempt stored: one admitted in that time would lose its file and its state to the
    /// owner. A stop that has answered `Ok` is a barrier against the old attempt's writes; one that
    /// has not answered is not.
    ///
    /// # Errors
    ///
    /// Returns the store's own words when the stored attempt could not be cleared, and a failure
    /// when the application ended the owner before it finished. The attempt's task has ended in
    /// the first case and in the second one that follows its end. A file that stays is marked as
    /// stopped once the owner has made its mark, and the next launch ends it without taking the
    /// attempt up; before the mark, which waits for a free worker and the records' writer lock
    /// with no bound, or when the store refused it, a file that stays is taken up at the next
    /// launch.
    pub async fn stop(self: &Arc<Self>) -> Result<()> {
        // An intake still waiting must hold nothing once this has ended what is held.
        self.void_intakes();
        // What is held now is what the stop is ending. An invitation that a newer intake holds
        // while the stop waits is that intake's own.
        *lock(&self.held) = None;
        let mut over = self.end_attempt();
        // The one wait. The outcome is cloned out of the channel's guard in the same expression:
        // the guard is not `Send` and must not be held across a later wait.
        let told = over
            .wait_for(Option::is_some)
            .await
            .map(|told| (*told).clone());
        match told {
            Ok(Some(Ended::Cleared)) => Ok(()),
            Ok(Some(Ended::Refused(refusal) | Ended::NotProved(refusal))) => Err(refusal),
            Ok(Some(Ended::Unconfirmed)) => Err(CommandError::local_failure(UNCONFIRMED)),
            Ok(Some(Ended::Unended) | None) | Err(_) => Err(CommandError::local_failure(UNENDED)),
        }
    }

    /// Orders a forget against the attempt of this device: stops the attempt, waits for its end, and
    /// refuses every start until the returned order is dropped.
    ///
    /// The device has one attempt's task at most, and `Self::run` is the only place that spawns
    /// it, whether the attempt was started by a person or resumed at a launch, and whether its host
    /// is known yet or not. A forget that wrote while that task waited on the network could not tell
    /// an attempt that began after it from one that began before it, and the one that began before
    /// would reach the records after the forget. So the order is taken first, which refuses every
    /// start from then on, and the task is ended by the owner that a stop uses: the stored attempt
    /// is marked as stopped, the task is aborted and awaited, and what it stored is cleared. A task
    /// inside a blocking call ends only when the call returns, so the wait has a bound, and a
    /// forget that the attempt keeps waiting fails: the host stays listed, and the attempt has been
    /// stopped.
    ///
    /// The caller waits here with no lock held: the owner's own steps take the choice gate and the
    /// records' writer lock, and the task needs them too.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the attempt did not end within the bound, and a failure when the
    /// application ended the owner before it knew that the task had ended. A clear of the stored
    /// attempt that the owner could not finish is no failure of the order: the task has ended, and
    /// the forget then deals with the file that stands.
    pub async fn order_forget(self: &Arc<Self>) -> Result<ForgetOrder> {
        let order = {
            lock(&self.running).forgetting += 1;
            ForgetOrder {
                device: Arc::clone(self),
            }
        };
        let Some(mut over) = self.end_attempt_for_forget() else {
            return Ok(order);
        };
        #[cfg(feature = "testing")]
        let bound = *lock(&self.forget_wait);
        #[cfg(not(feature = "testing"))]
        let bound = FORGET_WAITS_FOR_ATTEMPT;
        // The outcome is cloned out of the channel's guard in the same expression: the guard is not
        // `Send` and must not be held across a later wait.
        let told = tokio::time::timeout(bound, over.wait_for(Option::is_some))
            .await
            .map(|told| told.map(|told| (*told).clone()));
        match told {
            Err(_elapsed) => Err(CommandError::refused(
                "Could not forget yet: a pairing is still stopping. Try again.",
            )),
            Ok(Ok(Some(Ended::Cleared | Ended::Refused(_) | Ended::Unconfirmed))) => Ok(order),
            // A stop that is not proved leaves an attempt that a later start may take up: the
            // forget does not go on over it.
            Ok(Ok(Some(Ended::NotProved(refusal)))) => Err(refusal),
            Ok(Ok(Some(Ended::Unended) | None) | Err(_)) => {
                Err(CommandError::local_failure(UNENDED))
            }
        }
    }

    /// Bounds how long a forget waits for the attempt to end, for a case that holds the attempt.
    #[cfg(feature = "testing")]
    pub fn bound_the_forget_wait(&self, within: Duration) {
        *lock(&self.forget_wait) = within;
    }

    /// Gives the handle of the task that runs the attempt back, so that a suite can wait until the
    /// task has ended by itself. The task is not aborted, and the device takes a new attempt where
    /// it was.
    #[cfg(feature = "testing")]
    pub fn take_attempt_task(&self) -> Option<tauri::async_runtime::JoinHandle<()>> {
        lock(&self.running).task.take()
    }

    /// The end of the attempt's task for a forget: begins it when a task runs, joins the owner that
    /// already ends one, and says none when no task runs.
    fn end_attempt_for_forget(self: &Arc<Self>) -> Option<watch::Receiver<Option<Ended>>> {
        let running = lock(&self.running);
        if let Some(over) = &running.ending {
            return Some(over.clone());
        }
        running
            .task
            .as_ref()
            .is_some_and(|task| !task.inner().is_finished())
            .then(|| self.begin_ending(running))
    }

    /// Takes the attempt's task, aborts it and gives it to a new owner, or joins the owner that
    /// already ends it. Under one hold of the running record, so the task is taken and the mark set
    /// at the same instant; the owner is made before it is spawned, so an owner future dropped
    /// before its first poll still leaves a guard that tells an outcome. A stop dropped before its
    /// first poll does nothing: it has taken nothing and set no mark.
    fn end_attempt(self: &Arc<Self>) -> watch::Receiver<Option<Ended>> {
        let running = lock(&self.running);
        if let Some(over) = &running.ending {
            return over.clone();
        }
        self.begin_ending(running)
    }

    /// Ends a stop that a file marked in an earlier run left, unless this device has an attempt's
    /// task, running or finished, or an owner already ends one. Both are looked at under the one
    /// hold of the running record that takes the task: an attempt that a command started after the
    /// launch read the file is that attempt's own, whether it still runs or has ended, and nobody
    /// stopped it.
    fn end_stopped_at_launch(self: &Arc<Self>) {
        let running = lock(&self.running);
        if running.task.is_some() || running.ending.is_some() {
            return;
        }
        drop(self.begin_ending(running));
    }

    /// Takes the attempt's task, aborts it and spawns the owner that ends it, with the running
    /// record held by the caller.
    fn begin_ending(
        self: &Arc<Self>,
        mut running: MutexGuard<'_, Running>,
    ) -> watch::Receiver<Option<Ended>> {
        let task = running.task.take();
        if let Some(task) = &task {
            task.abort();
        }
        let (told, over) = watch::channel(None);
        running.ending = Some(over.clone());
        drop(running);
        let ending = Ending {
            device: Arc::clone(self),
            told,
            outcome: None,
            ended: false,
        };
        tauri::async_runtime::spawn(ending.run(task));
        over
    }

    /// Why a start, or a change of the service, is refused now, when it is.
    fn refusal(&self, running_words: &'static str) -> Option<CommandError> {
        lock(&self.running).refusal(running_words)
    }

    /// Why an attempt is refused while the file that keeps the host in use is not on disk.
    fn unsaved_refusal(&self) -> Option<CommandError> {
        lock(&self.unmigrated).as_ref().map(NotMigrated::refusal)
    }

    /// What a person is shown of the held invitation, dropping it once it is too old.
    fn held_summary(&self) -> Option<InvitationSummary> {
        let mut held = lock(&self.held);
        if held.as_ref().is_some_and(Held::is_stale) {
            *held = None;
        }
        held.as_ref().map(|held| held.invitation.summary())
    }

    /// Runs one attempt, unless another is running or the owner of a stop is still ending one.
    fn run<F, Attempt>(self: &Arc<Self>, attempt: F) -> Result<()>
    where
        F: FnOnce(Arc<Pairing>, watch::Sender<AttemptState>) -> Attempt + Send + 'static,
        Attempt: Future<Output = ()> + Send + 'static,
    {
        if let Some(refusal) = self.unsaved_refusal() {
            return Err(refusal);
        }
        let mut running = lock(&self.running);
        if let Some(refusal) = running.refusal("an attempt is already running") {
            return Err(refusal);
        }
        // What an intake still waiting would hold is no longer wanted: an attempt has begun, and an
        // invitation held beside it is not the one this attempt uses.
        self.void_intakes();
        *lock(&self.held) = None;
        let pairing = Arc::clone(&self.pairing);
        let progress = self.progress.clone();
        let device = Arc::downgrade(self);
        running.task = Some(tauri::async_runtime::spawn(async move {
            attempt(pairing, progress).await;
            if let Some(device) = device.upgrade() {
                (device.changed)();
            }
        }));
        drop(running);
        // The attempt does not wait for it.
        self.resumed();
        Ok(())
    }
}
