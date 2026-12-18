//! What a restore needs to know: where each session started, and which sessions a restart closed.
//!
//! Two facts, kept in one small file of the environment's state directory:
//!
//! * **Where a session started.** At each create whose root is a shell, once the session is made,
//!   the host saves the folder's real path, the identity of the volume it is on, and its number on
//!   that volume. A device number is not saved: it can change at a restart. A part of the identity
//!   that cannot be read leaves the entry saying so, and a later check of it answers "cannot
//!   check". The read never holds the create: it runs on a thread of its own, with a short bound
//!   on how long its answer is taken. A read that answers in time and finds that the path is no
//!   folder leaves the entry with no folder (the session started somewhere else). A read that is
//!   late, that cannot read the path or that cannot be started leaves the entry with the path that
//!   the create asked for, with no volume and no number: the folder that the session was asked to
//!   start in, which this host could not check. The worker's own report does not say which folder
//!   it used.
//! * **Which sessions a restart closed.** The list holds every session that a shell root made and
//!   that has not left it. A session leaves the list at once when a person or a client asked it to
//!   close. After any other close (the shell ended, the worker crashed, the desktop went, a signal)
//!   it leaves ten minutes later, counted on the boot's continuous clock, so that a crash long
//!   before a reboot is not offered, and a shell that ends in a shutdown's last minutes is. A
//!   daemon that starts again in the same boot takes what fell due while none ran at its first
//!   sweep; the ten minutes belong to an entry that has a close time, never to a session that was
//!   alive when the boot ended. At the first
//!   start of a daemon in a new boot, after that daemon has recorded the earlier boot's closures
//!   and has given the list every closure that the registry holds for a listed session, the list
//!   is frozen as the offer: the entries of sessions that no longer live (where the kernel does not
//!   say that the worker runs) become offered. The list's own stamp says that a boot is new.
//!   A second start in the same boot freezes nothing. An offered entry stays until it is marked
//!   restored or dismissed, and goes after seven days either way.
//!
//! An entry holds the session's identity, its order, its folder, its last folder where it has one,
//! its state, and the time of its close and the time of its offer where it has them, and nothing
//! else.
//! How the session was launched is read from the registry's record of its create when a restore
//! needs it, so that a forged list cannot widen it. This module starts no process and answers no
//! request: the later parts of a restore read the offer, check entries and mark them through the
//! methods of [`Restore`].
//!
//! **Where a shell was last.** The list also keeps, beside an entry's start folder and never in its
//! place, the last folder that the session's root shell was read in. The one source is the
//! system's own record of that process's working folder, which the host reads for each live listed
//! session through the root process's identity (the pid with its start value, given at the
//! session's create and, after a restart in the same boot, from the worker's kept description; the
//! identity is kept in memory only, and a session with none is not read). The read is made by the
//! daemon's sweep every thirty seconds and by no other call; nothing is read at the host's stop. See
//! the sweep's own module. A restore tries the last folder first, then the start folder, then the
//! home folder, and says one sentence where it starts elsewhere (see the order's own module).
//!
//! A host that runs as the superuser writes no list. The file is read with the owner-checked
//! reader, with every field named, and written by a durable replacement. A file that fails the
//! reader or the layout is not used: the daemon starts with an empty list and keeps the reason in
//! [`Restore::notice`], in fixed words that never quote the file. One refusal keeps the file: where
//! its version is higher than this release's, or a member is unknown at this release's version (a
//! newer release wrote it), the file stays as it is. Nothing is written while it stands, the list
//! takes nothing from it, a session made meanwhile is listed in memory only, a restore is offered
//! nothing, and the notice says why. Every other file that cannot be used (a read that fails, a
//! size over the limit, a version lower than this release reads, a damaged list of version 1, a
//! list of this version that fails a limit, bytes that are no list) is replaced by the first write
//! of the start. A person then loses the offer of the sessions of the boot before, once. A list of
//! version 1 is read as it is (it has no last folders) and written again as version 2 at the start.
//! The list is written whole through the shared writer's temporary name, so a stop in the middle
//! of a write leaves the old list or the new one.
//!
//! **No call that changes the list waits for the disk.** A change is made in memory, and a snapshot
//! of the whole list goes to one writer thread that the list owns (see the outbox): the snapshot is
//! taken under the list's lock and written outside it, and a snapshot that a newer one overtakes
//! before the writer takes it is skipped. The writer ends when the list is dropped, after it has
//! written the newest snapshot, and a change made after that reaches no file. The one read of the
//! file, at [`Restore::open`], stays on the start path: one owner-checked read of a file of at most
//! about 4.5 million bytes in the state directory, the same read that the host's boot file beside it
//! has. It waits as long as that directory's disk does.
//!
//! A write that fails is tried again by the writer, to a wait of a minute at most, until it
//! succeeds, a newer snapshot replaces it, or the list is dropped, which gives it one last try. The
//! log hears of a run of failed writes once when it begins and once when it ends.
//!
//! **Privacy mode.** The list is a subsystem that privacy mode drives, through the hook that
//! [`Restore::privacy`] gives. Privacy mode clears every last folder and the start folders stay.
//! The clear is owed until the writer has written a snapshot of the cleared list and the disk took
//! it, so a refused write keeps it owed and the host's own schedule asks again; a list that writes
//! no file has nothing on disk to clear, and the file of a newer release keeps its last folders.
//! See the hook's own module.

mod folder;
mod order;
mod outbox;
mod privacy;
mod record;
mod sweep;

#[cfg(test)]
mod cases;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::SessionId;
use kr_protocol::session::ClosureReason;

use crate::privacy::PrivacyState;

pub use folder::{Answer, Asked, Look, Probe, SystemProbe, Threads};
pub use order::{Candidate, NAME_LIMIT, candidates, sentence, start_at};
pub use outbox::{Store, SystemStore};
pub use privacy::RestorePrivacy;
pub use record::{
    Entry, Folder, List, MAX_ENTRIES, MAX_PATH_BYTES, OLDEST_VERSION as OLDEST_RECORD_VERSION,
    Refused, State, VERSION as RECORD_VERSION,
};

use outbox::Outbox;

/// The name of the list's file in the state directory.
pub const RESTORE_FILE: &str = "restore";

/// How long after a close that nobody asked for an entry leaves the list, counted on the boot's
/// continuous clock: a change of the wall clock moves no entry's time.
pub const GRACE_MS: u64 = 10 * 60 * 1000;

/// How long an offered entry stays, from the moment it was offered.
pub const OFFER_LIFE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// How long the daemon waits between looks at what has become due to leave the list.
const SWEEP_PERIOD_MS: u64 = 30_000;

/// How long the read of a session's start folder is taken to answer, counted on the boot's
/// continuous clock. A later answer is dropped and the entry keeps no folder, so a mount that wakes
/// up a day later says nothing of the day before.
const READ_BOUND_MS: u64 = 5_000;

/// How long one sweep's reads of the shells' folders are taken to answer, as a whole, counted on
/// the boot's continuous clock. It is a third of the sweep's period, so that a pass that ends at
/// its bound ends well before the next begins; a read that returns later is dropped and read again
/// at the next sweep.
const SWEEP_BOUND_MS: u64 = 10_000;

/// The most threads that looks at folders may hold at once, between the reads at creates, the
/// checks of the offer and the sweep of the shells' folders (which takes a place only while fewer
/// than half are held).
const MOST_THREADS: usize = 8;

/// The time the list reads, so that a case can move it.
///
/// Two clocks, and each bound uses the one that fits it. The wall clock dates what the file keeps
/// across boots (the time of a close, the time of an offer, and the seven days of an offer). The
/// boot's continuous clock counts the bounds that run inside one boot (the ten minutes after a
/// close, and the bound on a read): a person or a time service that sets the wall clock moves it
/// by nothing, and it means nothing across boots.
pub trait Clock: Send + Sync + 'static {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;

    /// Milliseconds since this boot, on the machine's continuous clock.
    fn boot_ms(&self) -> u64;
}

/// The host's own clocks.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostClock;

impl Clock for HostClock {
    fn now_ms(&self) -> u64 {
        kr_ipc::now_ms().get()
    }

    fn boot_ms(&self) -> u64 {
        kr_ipc::clock::boot_elapsed_ms()
    }
}

/// The reading of the boot's clock at which the ten minutes after a close made at `closed_at_ms`
/// (by the wall clock) end. The time since the close is read from the wall clock once, here: a
/// wall clock that was set back since then reads as no time, so the entry waits its ten minutes
/// from now at most, and one that was set forward moves the end by what it was set.
fn grace_ends(clock: &dyn Clock, closed_at_ms: u64) -> u64 {
    let ago = clock.now_ms().saturating_sub(closed_at_ms);
    clock.boot_ms().saturating_add(GRACE_MS.saturating_sub(ago))
}

/// What the list stands on: who runs the daemon, what the file system says, and the time.
#[derive(Clone)]
pub struct Seams {
    /// Whether the daemon runs as the superuser, which writes no list.
    pub root: bool,
    /// The file system and its mounts.
    pub probe: Arc<dyn Probe>,
    /// Where the list's bytes are written.
    pub store: Arc<dyn Store>,
    /// The time.
    pub clock: Arc<dyn Clock>,
    /// The bound on the threads that looks at folders hold.
    pub most_threads: usize,
    /// How long a read at a create is taken to answer, in milliseconds.
    pub read_bound_ms: u64,
    /// How long one sweep's reads of the shells' folders are taken to answer, as a whole, in
    /// milliseconds.
    pub sweep_bound_ms: u64,
    /// How long the daemon waits between its sweeps, in milliseconds.
    pub sweep_period_ms: u64,
    /// Where privacy mode stands, as the delivery module publishes it. The sweep reads no folder
    /// while it is on, and drops a result that began under another generation of it.
    pub privacy: PrivacyState,
    /// How long the writer waits before it tries a write that failed again, in milliseconds. The
    /// host has no such seam: its wait is a second, and doubles to a minute at most.
    #[cfg(any(test, feature = "testing"))]
    pub write_retry_ms: u64,
}

impl Seams {
    /// The host's own, with the published state of privacy mode that it reads.
    #[must_use]
    pub fn system(privacy: PrivacyState) -> Self {
        Self {
            root: running_as_root(),
            probe: Arc::new(SystemProbe),
            store: Arc::new(SystemStore),
            clock: Arc::new(HostClock),
            most_threads: MOST_THREADS,
            read_bound_ms: READ_BOUND_MS,
            sweep_bound_ms: SWEEP_BOUND_MS,
            sweep_period_ms: SWEEP_PERIOD_MS,
            privacy,
            #[cfg(any(test, feature = "testing"))]
            write_retry_ms: 1_000,
        }
    }
}

/// Whether this process runs as the superuser.
#[cfg(unix)]
fn running_as_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// Windows has no superuser that this list distinguishes.
#[cfg(not(unix))]
const fn running_as_root() -> bool {
    false
}

/// What a person chose for an offered entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// A restore of the entry made a session.
    Restored,
    /// The person chose not to restore it.
    Dismissed,
}

/// The restore list of one environment.
///
/// The daemon holds the one handle. Dropping it ends the list's writer, so a daemon that is
/// dropped has written its last before its singleton lock goes; what a thread of a look still holds
/// changes memory only.
pub struct Restore {
    shared: Arc<Shared>,
    /// The writer's thread, which the drop ends.
    writer: Option<std::thread::JoinHandle<()>>,
}

/// What a thread that outlives a call holds: the list in memory, the way to the writer, and what
/// the looks and the sweep read through. It writes no file itself.
struct Shared {
    /// Whether this list writes its file: not the superuser's, and not one that stands on a file
    /// of a newer release.
    writes: bool,
    clock: Arc<dyn Clock>,
    probe: Arc<dyn Probe>,
    /// The places of the threads that look at folders, for the reads at creates, the checks of the
    /// offer and the sweep.
    threads: Threads,
    read_bound_ms: u64,
    sweep_bound: Duration,
    sweep_period: Duration,
    privacy: PrivacyState,
    inner: Mutex<Inner>,
    outbox: Arc<Outbox>,
}

struct Inner {
    list: List,
    /// The root process of each listed session whose identity is known, with what the sweep last
    /// read of its folder. Kept in memory only.
    roots: BTreeMap<SessionId, sweep::Rooted>,
    /// The sessions whose read of their shell's folder has begun on a thread and has not returned:
    /// each has one read at a time, however long a mount holds it.
    reading: BTreeSet<SessionId>,
    /// How many sweeps have given out their reads, which moves the one that a sweep begins with.
    sweep_turn: usize,
    /// For each listed entry that has a close time, the reading of the boot's clock at which its
    /// ten minutes end. It is kept in memory only: the file keeps the wall clock's time of the
    /// close, and a daemon that starts again works the end out from it once, at `open`.
    grace_ends: BTreeMap<SessionId, u64>,
    /// Why the file was not used at the start, where it was not.
    refused: Option<String>,
    /// Whether the last entry that was wanted found the list full.
    full: bool,
    /// The sessions whose folder was never read, because no thread was free to start the look
    /// when their entry was made. The notice says so while one of them is still on the list.
    unread: BTreeSet<SessionId>,
    /// The shells' creates in flight: a session that has been reserved and has no entry yet. A
    /// session whose shell ended between the worker's report and the entry has its closure held
    /// here, and the entry takes it when it is made. A session that is not here (a workflow node's,
    /// or one that was never reserved) holds no closure.
    early: BTreeMap<SessionId, Early>,
    /// The number the next create in flight is marked with.
    next_early: u64,
}

/// A create in flight, and the closure that came before its entry, if one did.
struct Early {
    /// When it was marked, so that the oldest is the one that goes where the set is full.
    marked: u64,
    closure: Option<(ClosureReason, u64)>,
}

impl Inner {
    /// Whether an entry on the list has a folder that was never read.
    fn has_unread(&self) -> bool {
        self.list
            .entries
            .iter()
            .any(|entry| self.unread.contains(&entry.session_id))
    }
}

/// How many creates in flight are marked. The oldest goes where the set is full.
const MOST_EARLY: usize = 256;

impl Restore {
    /// Opens the list at `path`, or an empty list where there is none or it cannot be used.
    #[must_use]
    pub fn open(path: PathBuf, seams: Seams) -> Self {
        // `stands`: a file that a newer release may have written is left as it is, and nothing is
        // written while it stands.
        let (mut list, refused, stands) = if seams.root {
            (List::empty(), None, false)
        } else {
            match kr_ipc::paths::read_owner_only_file(&path, record::FILE_LIMIT) {
                Ok(None) => (List::empty(), None, false),
                Ok(Some(bytes)) => match List::parse(&bytes) {
                    Ok(list) => (list, None, false),
                    Err(refused) if refused.newer => (
                        List::empty(),
                        Some(format!(
                            "the restore list is of a newer release and is left as it is, with \
                             nothing written while it stands: {}",
                            refused.reason
                        )),
                        true,
                    ),
                    Err(refused) => (
                        List::empty(),
                        Some(format!("the restore list was not used: {}", refused.reason)),
                        false,
                    ),
                },
                Err(error) => (
                    List::empty(),
                    Some(format!("the restore list was not used: {error}")),
                    false,
                ),
            }
        };
        let writes = !seams.root && !stands;
        // A list of version 1 is read as it is, and is written again as the current version once,
        // at this start: a start in the same boot freezes and writes nothing, so the file would
        // stay at version 1 until something changed. The migration goes with `parse`'s arm of it.
        let migrated = list.version != record::VERSION;
        list.version = record::VERSION;
        // An entry that closed before this daemon started has its ten minutes counted from here:
        // what fell due while no daemon ran is due now, and the first sweep takes it.
        let grace_ends = list
            .entries
            .iter()
            .filter(|entry| entry.state == State::Listed)
            .filter_map(|entry| {
                Some((
                    entry.session_id,
                    grace_ends(&*seams.clock, entry.closed_at_ms?),
                ))
            })
            .collect();
        let outbox = Outbox::new(path, seams.store);
        #[cfg(any(test, feature = "testing"))]
        let outbox = outbox.with_first_retry(Duration::from_millis(seams.write_retry_ms));
        let outbox = Arc::new(outbox);
        // The superuser's host writes no list, and neither does a host that keeps a newer
        // release's file as it is, so neither has a writer.
        let writer = if writes {
            // What a stop in the middle of an earlier daemon's write left beside the file holds a
            // whole list, last folders included: it goes before the first write of this start.
            outbox.remove_leftovers_at_start();
            start_writer(&outbox)
        } else {
            None
        };
        let restore = Self {
            shared: Arc::new(Shared {
                writes,
                clock: seams.clock,
                probe: seams.probe,
                threads: Threads::new(seams.most_threads),
                read_bound_ms: seams.read_bound_ms,
                sweep_bound: Duration::from_millis(seams.sweep_bound_ms),
                sweep_period: Duration::from_millis(seams.sweep_period_ms),
                privacy: seams.privacy,
                inner: Mutex::new(Inner {
                    list,
                    roots: BTreeMap::new(),
                    reading: BTreeSet::new(),
                    sweep_turn: 0,
                    grace_ends,
                    refused,
                    full: false,
                    unread: BTreeSet::new(),
                    early: BTreeMap::new(),
                    next_early: 0,
                }),
                outbox,
            }),
            writer,
        };
        if migrated && writes {
            let mut inner = restore.shared.lock();
            restore.shared.snapshot(&mut inner);
        }
        restore
    }

    /// Why the list is empty or stale, where it is: a file that could not be used at the start, a
    /// list that has no room, an entry whose folder was never read, or a write that failed since.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        let inner = self.shared.lock();
        inner
            .refused
            .clone()
            .or_else(|| inner.full.then(|| "the restore list is full".to_owned()))
            .or_else(|| {
                inner.has_unread().then(|| {
                    "the folder of a session was not read, because no thread was free to read it"
                        .to_owned()
                })
            })
            .or_else(|| self.shared.outbox.failure())
    }

    /// Waits until the file holds every change made so far, or a newer one: for the suites that
    /// read it. The daemon never calls it.
    #[cfg(any(test, feature = "testing"))]
    pub async fn settled(&self) {
        self.shared.outbox.settled().await;
    }

    /// How many threads that look at folders are alive now.
    #[must_use]
    pub fn live_threads(&self) -> usize {
        self.shared.threads.live()
    }

    /// The entries as they stand in memory, for the suites that read them. The daemon never calls
    /// it.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn entries(&self) -> Vec<Entry> {
        self.shared.lock().list.entries.clone()
    }

    /// Reads the folders of the listed shells once, as the daemon's sweep does at each period, for
    /// the cases that need the read at a moment of their own (unix only, as those cases are). The
    /// daemon never calls it.
    #[cfg(all(test, unix))]
    pub(crate) async fn read_folders_once(&self) {
        self.shared.read_folders().await;
    }

    /// The sessions that stand listed, in the order they were made: the ones that a start asks the
    /// registry about before it freezes the list.
    #[must_use]
    pub fn listed(&self) -> Vec<SessionId> {
        let inner = self.shared.lock();
        let mut listed: Vec<&Entry> = inner
            .list
            .entries
            .iter()
            .filter(|entry| entry.state == State::Listed)
            .collect();
        listed.sort_by_key(|entry| entry.order);
        listed.into_iter().map(|entry| entry.session_id).collect()
    }

    /// A create of a shell has reserved the session `session_id`, and its worker has not reported
    /// itself yet. A closure of the session that comes before its entry is held until the entry is
    /// made, and a closure of any session that was not marked is not held.
    ///
    /// At most `MOST_EARLY` (256) creates are marked at once. A create that never reports leaves its
    /// mark until newer ones push it out, oldest first.
    pub fn expecting(&self, session_id: SessionId) {
        let mut inner = self.shared.lock();
        if inner.early.contains_key(&session_id)
            || inner
                .list
                .entries
                .iter()
                .any(|entry| entry.session_id == session_id)
        {
            return;
        }
        if inner.early.len() >= MOST_EARLY
            && let Some(oldest) = inner
                .early
                .iter()
                .min_by_key(|(_, early)| early.marked)
                .map(|(session_id, _)| *session_id)
        {
            inner.early.remove(&oldest);
        }
        let marked = inner.next_early;
        inner.next_early = marked.saturating_add(1);
        inner.early.insert(
            session_id,
            Early {
                marked,
                closure: None,
            },
        );
    }

    /// A session has been made and its worker has reported itself, and its root is a shell.
    ///
    /// Keep the requested folder or the default the worker reported. An unknown folder
    /// leaves the session listed without a path. The folder check runs on its own thread.
    pub fn created(&self, session_id: SessionId, start: Option<&str>) {
        let start = start.filter(|path| record::path_is_kept(path));
        let asked = start.map(|path| Folder {
            path: path.to_owned(),
            volume: None,
            file_id: None,
        });
        {
            let mut inner = self.shared.lock();
            if inner
                .list
                .entries
                .iter()
                .any(|entry| entry.session_id == session_id)
            {
                return;
            }
            let early = inner
                .early
                .remove(&session_id)
                .and_then(|early| early.closure);
            if early.is_some_and(|(reason, _)| reason == ClosureReason::CloseRequested) {
                return;
            }
            if inner.list.entries.len() >= MAX_ENTRIES && !make_room(&mut inner.list) {
                inner.full = true;
                return;
            }
            inner.full = false;
            let order = inner.list.next_order;
            inner.list.next_order = order.saturating_add(1);
            inner.list.entries.push(Entry {
                session_id,
                order,
                folder: asked,
                last_folder: None,
                closed_at_ms: early.map(|(_, closed_at_ms)| closed_at_ms),
                state: State::Listed,
                offered_at_ms: None,
            });
            if let Some((_, closed_at_ms)) = early {
                let ends = grace_ends(&*self.shared.clock, closed_at_ms);
                inner.grace_ends.insert(session_id, ends);
            }
            self.shared.snapshot(&mut inner);
        }
        let Some(path) = start else {
            return;
        };
        let Some(place) = self.shared.threads.take() else {
            self.shared.lock().unread.insert(session_id);
            return;
        };
        let (shared, probe) = (Arc::clone(&self.shared), Arc::clone(&self.shared.probe));
        let (path, began, bound) = (
            path.to_owned(),
            self.shared.clock.boot_ms(),
            self.shared.read_bound_ms,
        );
        // The place goes into the thread and comes back when the look returns. A thread that
        // cannot be started drops the closure, and the place with it. The thread changes memory
        // only: the writer owns the file.
        let started = std::thread::Builder::new()
            .name("kr-restore-folder".to_owned())
            .spawn(move || {
                let _place = place;
                let look = probe.look(std::path::Path::new(&path));
                // A look that answers late, or that could not read the path, leaves the entry
                // with its original path.
                if shared.clock.boot_ms() <= began.saturating_add(bound)
                    && let Some(folder) = found_folder(&look)
                {
                    shared.fill(session_id, folder);
                }
            });
        if started.is_err() {
            self.shared.lock().unread.insert(session_id);
        }
    }

    /// A session's closure has been recorded.
    ///
    /// A close that a person or a client asked for takes the entry off the list at once, an offered
    /// entry too: a person's own close ends the offer. Any other close gives a listed entry the time
    /// of the close, and it leaves the list ten minutes later; it leaves an offered entry as it is.
    pub fn closed(&self, session_id: SessionId, reason: ClosureReason, closed_at_ms: u64) {
        let mut inner = self.shared.lock();
        let asked_for = reason == ClosureReason::CloseRequested;
        let Some(position) = inner.list.entries.iter().position(|entry| {
            entry.session_id == session_id
                && (entry.state == State::Listed || (asked_for && entry.state == State::Offered))
        }) else {
            // A closure of a session with no entry is held for the entry only where the session
            // is a shell's create in flight.
            if let Some(early) = inner.early.get_mut(&session_id) {
                early.closure = Some((reason, closed_at_ms));
            }
            return;
        };
        if asked_for {
            inner.list.entries.remove(position);
        } else {
            inner.list.entries[position].closed_at_ms = Some(closed_at_ms);
            let ends = grace_ends(&*self.shared.clock, closed_at_ms);
            inner.grace_ends.insert(session_id, ends);
        }
        self.shared.snapshot(&mut inner);
    }

    /// The daemon of boot `boot` has recorded the earlier boot's closures.
    ///
    /// The first start in a new boot freezes the list as the offer: each listed entry whose session
    /// is not in `alive` is offered. `alive` holds the sessions whose workers the kernel says run,
    /// and the caller has applied every closure that the registry holds (see [`Restore::closed`])
    /// before this call. A new boot is a boot that differs from the list's own stamp; a start in the
    /// boot that last used the list freezes nothing, and neither does the first start on a list no
    /// boot has used.
    pub fn begin_boot(&self, boot: &BootIdentity, alive: &BTreeSet<SessionId>) {
        let now = self.shared.clock.now_ms();
        let mut inner = self.shared.lock();
        if inner.list.boot.as_ref() == Some(boot) {
            return;
        }
        if inner.list.boot.is_some() {
            for entry in &mut inner.list.entries {
                if entry.state == State::Listed && !alive.contains(&entry.session_id) {
                    entry.state = State::Offered;
                    entry.offered_at_ms = Some(now);
                }
            }
        }
        inner.list.boot = Some(boot.clone());
        self.shared.snapshot(&mut inner);
    }

    /// The daemon of boot `boot` has recorded the earlier boot's closures: freezes the list as the
    /// offer, and from here on removes what falls due and, every thirty seconds, reads the folders
    /// that the shells of listed sessions stand in.
    pub fn begin(&self, boot: &BootIdentity, alive: &BTreeSet<SessionId>) {
        self.begin_boot(boot, alive);
        let weak = Arc::downgrade(&self.shared);
        let period = self.shared.sweep_period;
        // Owned by the list: it ends when the list is dropped, or with the daemon's runtime.
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(period).await;
                let Some(shared) = weak.upgrade() else {
                    return;
                };
                if shared.outbox.is_stopped() {
                    return;
                }
                shared.sweep();
                shared.read_folders().await;
            }
        });
    }

    /// Removes what has fallen due: an entry whose ten minutes after a close that nobody asked for
    /// have passed on the boot's clock, whether or not a daemon ran through them, and an offered
    /// entry seven days (by the wall clock) after it was offered.
    pub fn sweep(&self) {
        self.shared.sweep();
    }

    /// The entries that a restart closed and the person has not yet seen through, by order: those
    /// offered, and those since marked, which stay to show their result.
    ///
    /// Nothing calls this yet, and it trusts its caller: the folders in the entries are as they
    /// were saved and are not checked, and no right to create or to read a source session is asked
    /// here. The engine of the later part owns those checks, and restores only entries that come
    /// back from [`Restore::check`].
    #[must_use]
    pub fn offer(&self) -> Vec<Entry> {
        let now = self.shared.clock.now_ms();
        let mut offered: Vec<Entry> = self
            .shared
            .lock()
            .list
            .entries
            .iter()
            .filter(|entry| {
                entry.state != State::Listed
                    && entry
                        .offered_at_ms
                        .is_some_and(|offered| now < offered.saturating_add(OFFER_LIFE_MS))
            })
            .cloned()
            .collect();
        offered.sort_by_key(|entry| entry.order);
        offered
    }

    /// Marks an offered entry as restored or dismissed. Nothing else is marked: an entry that is
    /// not offered, or has been marked, is left as it is, and the answer says whether it was
    /// marked.
    ///
    /// Nothing calls this yet, and it trusts its caller: it asks neither who is asking nor whether
    /// a restore was made. The engine of the later part owns those checks and marks an entry only
    /// after it has admitted the attempt.
    pub fn mark(&self, session_id: SessionId, mark: Mark) -> bool {
        let mut inner = self.shared.lock();
        let Some(entry) = inner
            .list
            .entries
            .iter_mut()
            .find(|entry| entry.session_id == session_id && entry.state == State::Offered)
        else {
            return false;
        };
        entry.state = match mark {
            Mark::Restored => State::Restored,
            Mark::Dismissed => State::Dismissed,
        };
        // A marked entry is not restored from again, so its last folder has no use: it does not
        // stay for the seven days that the entry does.
        entry.last_folder = None;
        self.shared.snapshot(&mut inner);
        true
    }

    /// Checks saved entries against the folders as they are now, all under one time limit.
    ///
    /// `host_has_desktop` says whether this host has a desktop, which an entry bound to one needs.
    /// Each answer is one of five; see [`Answer`].
    pub async fn check(
        &self,
        asked: &[Asked],
        host_has_desktop: bool,
        budget: Duration,
    ) -> Vec<(SessionId, Answer)> {
        folder::check_within(
            &self.shared.probe,
            &self.shared.threads,
            &self.shared.clock,
            asked,
            host_has_desktop,
            budget,
        )
        .await
    }
}

impl Drop for Restore {
    /// Ends the writer: it writes the newest snapshot it holds and ends, and this returns when it
    /// has. A write that the disk holds is waited for, with no bound: the daemon's stop has none
    /// for its last writes either, and the system ends the process at its own stop deadline.
    fn drop(&mut self) {
        self.shared.outbox.stop();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the list as it is, under the list's lock, and hands it to the writer. It encodes
    /// memory and puts a snapshot in the outbox: it never waits for the disk.
    fn snapshot(&self, inner: &mut Inner) {
        if !self.writes {
            return;
        }
        match inner.list.encode() {
            Ok(bytes) => self.outbox.put(bytes),
            Err(reason) => self.outbox.fail(&reason),
        }
    }

    /// Puts what a look in time found into the session's entry: the folder, or nothing where the
    /// path is no folder.
    fn fill(&self, session_id: SessionId, folder: Option<Folder>) {
        let mut inner = self.lock();
        if let Some(entry) = inner
            .list
            .entries
            .iter_mut()
            .find(|entry| entry.session_id == session_id)
        {
            entry.folder = folder;
            self.snapshot(&mut inner);
        }
    }

    fn sweep(&self) {
        let (now, boot_now) = (self.clock.now_ms(), self.clock.boot_ms());
        let mut guard = self.lock();
        let inner = &mut *guard;
        let before = inner.list.entries.len();
        let ends_at = &inner.grace_ends;
        inner.list.entries.retain(|entry| match entry.state {
            // An entry with no close time belongs to a session that has not closed: no ten
            // minutes run for it, whatever the clocks say.
            State::Listed => entry.closed_at_ms.is_none_or(|_| {
                ends_at
                    .get(&entry.session_id)
                    .is_none_or(|ends| boot_now < *ends)
            }),
            State::Offered | State::Restored | State::Dismissed => entry
                .offered_at_ms
                .is_none_or(|offered| now < offered.saturating_add(OFFER_LIFE_MS)),
        });
        let entries = &inner.list.entries;
        inner
            .grace_ends
            .retain(|session_id, _| entries.iter().any(|entry| entry.session_id == *session_id));
        inner
            .unread
            .retain(|session_id| entries.iter().any(|entry| entry.session_id == *session_id));
        inner.forget_unlisted();
        if inner.list.entries.len() != before {
            self.snapshot(inner);
        }
    }
}

/// Starts the list's one writer thread on `outbox`. A thread that cannot be started leaves a list
/// that is kept in memory only, and says so in the notice.
fn start_writer(outbox: &Arc<Outbox>) -> Option<std::thread::JoinHandle<()>> {
    let writer = Arc::clone(outbox);
    match std::thread::Builder::new()
        .name("kr-restore-writer".to_owned())
        .spawn(move || writer.run())
    {
        Ok(handle) => Some(handle),
        Err(error) => {
            outbox.stop();
            outbox.fail(&error.to_string());
            None
        }
    }
}

/// What a look that answered in time says of the entry's folder, in the form the list keeps: the
/// folder as it was found, nothing where the path is not a folder (the session started somewhere
/// else, so the entry names no folder), and no word where the look could not read the path or the
/// path it found cannot be kept (the entry keeps the path that was asked for).
fn found_folder(look: &Look) -> Option<Option<Folder>> {
    match look {
        Look::Missing => Some(None),
        Look::Unreadable => None,
        Look::Present { real, .. } => {
            let path = real.to_str().filter(|path| record::path_is_kept(path))?;
            let (volume, file_id) = folder::identity_of(look);
            Some(Some(Folder {
                path: path.to_owned(),
                volume,
                file_id,
            }))
        }
    }
}

/// Makes room for one more entry by dropping the oldest one that is no longer live: a dismissed or
/// restored one first, then an offered one. A list of live sessions only has no room.
fn make_room(list: &mut List) -> bool {
    let weight = |entry: &Entry| match entry.state {
        State::Dismissed | State::Restored => Some(0_u8),
        State::Offered => Some(1),
        State::Listed => entry.closed_at_ms.map(|_| 2),
    };
    let victim = list
        .entries
        .iter()
        .enumerate()
        .filter_map(|(position, entry)| Some((weight(entry)?, entry.order, position)))
        .min();
    victim.is_some_and(|(_, _, position)| {
        list.entries.remove(position);
        true
    })
}
