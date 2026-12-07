//! What a restore needs to know: where each session started, and which sessions a restart closed.
//!
//! Two facts, kept in one small file of the environment's state directory:
//!
//! * **Where a session started.** At each create whose root is a shell, once the session is made,
//!   the host saves the folder's real path, the identity of the volume it is on, and its number on
//!   that volume. A device number is not saved: it can change at a restart. A part of the identity
//!   that cannot be read leaves the entry saying so, and a later check of it answers "cannot
//!   check". The read never holds the create: it runs on a thread of its own, with a short bound
//!   on how long its answer is taken, and a create whose read is late has an entry with no folder.
//! * **Which sessions a restart closed.** The list holds every session that a shell root made and
//!   that has not left it. A session leaves the list at once when a person or a client asked it to
//!   close. After any other close (the shell ended, the worker crashed, the desktop went, a signal)
//!   it leaves ten minutes later, if the daemon still runs then, so that a crash weeks before a
//!   restart is not offered, and a shell that ends in a shutdown's last minutes is. At the first
//!   start of a daemon in a new boot, after that daemon has recorded the earlier boot's closures,
//!   the list is frozen as the offer: the entries of sessions that no longer live become offered.
//!   A second start in the same boot freezes nothing. An offered entry stays until it is marked
//!   restored or dismissed, and goes after seven days either way.
//!
//! An entry holds the session's identity, its order, its folder and its state, and nothing else.
//! How the session was launched is read from the registry's record of its create when a restore
//! needs it, so that a forged list cannot widen it. This module starts no process and answers no
//! request: the later parts of a restore read the offer, check entries and mark them through the
//! methods of [`Restore`].
//!
//! A host that runs as the superuser writes no list. The file is read with the owner-checked
//! reader, with every field named, and written by a durable replacement. A file that fails the
//! reader or the layout is not used: the daemon starts with an empty list and keeps the reason in
//! [`Restore::notice`].

mod folder;
mod record;

#[cfg(test)]
mod cases;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::SessionId;
use kr_protocol::session::ClosureReason;
use kr_worker::privacy::KeptExplicitly;

pub use folder::{Answer, Asked, Look, Probe, SystemProbe, Threads};
pub use record::{Entry, Folder, List, MAX_ENTRIES, MAX_PATH_BYTES, State};

/// The name of the list's file in the state directory.
pub const RESTORE_FILE: &str = "restore";

/// How long after a close that nobody asked for an entry leaves the list.
pub const GRACE_MS: u64 = 10 * 60 * 1000;

/// How long an offered entry stays, from the moment it was offered.
pub const OFFER_LIFE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// How long the daemon waits between looks at what has become due to leave the list.
const SWEEP_PERIOD: Duration = Duration::from_secs(30);

/// How long the read of a session's start folder is taken to answer. A later answer is dropped and
/// the entry keeps no folder, so a mount that wakes up a day later says nothing of the day before.
const READ_BOUND_MS: u64 = 5_000;

/// The most threads that looks at folders may hold at once, between the reads at creates and the
/// checks of the offer.
const MOST_THREADS: usize = 8;

/// The time the list reads, so that a case can move it.
pub trait Clock: Send + Sync + 'static {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
}

/// The host's own clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct WallClock;

impl Clock for WallClock {
    fn now_ms(&self) -> u64 {
        kr_ipc::now_ms().get()
    }
}

/// What the list stands on: who runs the daemon, what the file system says, and the time.
#[derive(Clone)]
pub struct Seams {
    /// Whether the daemon runs as the superuser, which writes no list.
    pub root: bool,
    /// The file system and its mounts.
    pub probe: Arc<dyn Probe>,
    /// The time.
    pub clock: Arc<dyn Clock>,
    /// The bound on the threads that looks at folders hold.
    pub most_threads: usize,
    /// How long a read at a create is taken to answer, in milliseconds.
    pub read_bound_ms: u64,
}

impl Seams {
    /// The host's own.
    #[must_use]
    pub fn system() -> Self {
        Self {
            root: running_as_root(),
            probe: Arc::new(SystemProbe),
            clock: Arc::new(WallClock),
            most_threads: MOST_THREADS,
            read_bound_ms: READ_BOUND_MS,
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

/// What privacy mode leaves of this list.
///
/// The list holds the folder each session started in and no more, which stays as a session's folder
/// stays in the summary of the session.
#[must_use]
pub fn kept() -> Vec<KeptExplicitly> {
    vec![KeptExplicitly {
        what: "the folders sessions started in, for restoring them",
        why: "a restore starts a session where the old one started, and a summary keeps that \
              folder too; the list holds nothing else of a session",
    }]
}

/// The restore list of one environment.
pub struct Restore {
    path: PathBuf,
    root: bool,
    probe: Arc<dyn Probe>,
    clock: Arc<dyn Clock>,
    threads: Threads,
    read_bound_ms: u64,
    /// When this daemon started: an entry that fell due before it was never seen to fall due by a
    /// daemon that ran, and stays.
    started_ms: u64,
    inner: Mutex<Inner>,
}

struct Inner {
    list: List,
    notice: Option<String>,
    /// Closures that arrived before their session was on the list: a session whose shell ended
    /// between the worker's report and the entry. The entry takes the closure when it is made.
    early: BTreeMap<SessionId, (ClosureReason, u64)>,
}

/// How many early closures are held. A closure of a session that is never listed (a workflow
/// node's) is held too, and the oldest goes first.
const MOST_EARLY: usize = 256;

impl Restore {
    /// Opens the list at `path`, or an empty list where there is none or it cannot be used.
    #[must_use]
    pub fn open(path: PathBuf, seams: Seams) -> Self {
        let (list, notice) = if seams.root {
            (List::empty(), None)
        } else {
            match kr_ipc::paths::read_owner_only_file(&path, record::FILE_LIMIT) {
                Ok(None) => (List::empty(), None),
                Ok(Some(bytes)) => match List::parse(&bytes) {
                    Ok(list) => (list, None),
                    Err(reason) => (
                        List::empty(),
                        Some(format!("the restore list was not used: {reason}")),
                    ),
                },
                Err(error) => (
                    List::empty(),
                    Some(format!("the restore list was not used: {error}")),
                ),
            }
        };
        Self {
            path,
            root: seams.root,
            probe: seams.probe,
            started_ms: seams.clock.now_ms(),
            clock: seams.clock,
            threads: Threads::new(seams.most_threads),
            read_bound_ms: seams.read_bound_ms,
            inner: Mutex::new(Inner {
                list,
                notice,
                early: BTreeMap::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes the list. A write that fails keeps the list in memory and says so in the notice.
    fn save(&self, inner: &mut Inner) {
        if self.root {
            return;
        }
        let written = inner
            .list
            .encode()
            .and_then(|bytes| {
                kr_ipc::paths::write_owner_only_file(&self.path, &bytes)
                    .map_err(|error| error.to_string())
            })
            .err();
        inner.notice = written.map(|reason| format!("the restore list was not written: {reason}"));
    }

    /// Why the list is empty or stale, where it is: a file that could not be used at the start, or
    /// a write that failed since.
    #[must_use]
    pub fn notice(&self) -> Option<String> {
        self.lock().notice.clone()
    }

    /// How many threads that look at folders are alive now.
    #[must_use]
    pub fn live_threads(&self) -> usize {
        self.threads.live()
    }

    /// A session has been made and its worker has reported itself, and its root is a shell.
    ///
    /// `requested` is the folder the create asked for: none means the worker's own default, the
    /// root folder. The entry is on the list when this returns; its folder follows from a thread of
    /// the list's own.
    pub fn created(self: &Arc<Self>, session_id: SessionId, requested: Option<&str>) {
        let requested = requested.unwrap_or("/");
        {
            let mut inner = self.lock();
            if inner
                .list
                .entries
                .iter()
                .any(|entry| entry.session_id == session_id)
            {
                return;
            }
            let early = inner.early.remove(&session_id);
            if early.is_some_and(|(reason, _)| reason == ClosureReason::CloseRequested) {
                return;
            }
            if inner.list.entries.len() >= MAX_ENTRIES && !make_room(&mut inner.list) {
                inner.notice = Some("the restore list is full".to_owned());
                return;
            }
            let order = inner.list.next_order;
            inner.list.next_order = order.saturating_add(1);
            inner.list.entries.push(Entry {
                session_id,
                order,
                folder: None,
                closed_at_ms: early.map(|(_, closed_at_ms)| closed_at_ms),
                state: State::Listed,
                offered_at_ms: None,
            });
            self.save(&mut inner);
        }
        if !record::path_is_kept(requested) {
            return;
        }
        let Some(place) = self.threads.take() else {
            return;
        };
        let (me, path, began) = (Arc::clone(self), requested.to_owned(), self.clock.now_ms());
        // The place goes into the thread and comes back when the look returns. A thread that
        // cannot be started drops the closure, and the place with it.
        let _ = std::thread::Builder::new()
            .name("kr-restore-folder".to_owned())
            .spawn(move || {
                let _place = place;
                let look = me.probe.look(std::path::Path::new(&path));
                if me.clock.now_ms() <= began.saturating_add(me.read_bound_ms) {
                    me.fill(session_id, folder_of(&look));
                }
            });
    }

    fn fill(&self, session_id: SessionId, folder: Option<Folder>) {
        let mut inner = self.lock();
        if let Some(entry) = inner
            .list
            .entries
            .iter_mut()
            .find(|entry| entry.session_id == session_id && entry.folder.is_none())
        {
            entry.folder = folder;
            self.save(&mut inner);
        }
    }

    /// A session's closure has been recorded.
    ///
    /// A close that a person or a client asked for takes the entry off the list at once. Any other
    /// close gives the entry the time of the close, and it leaves the list ten minutes later.
    pub fn closed(&self, session_id: SessionId, reason: ClosureReason, closed_at_ms: u64) {
        let mut inner = self.lock();
        let Some(position) = inner
            .list
            .entries
            .iter()
            .position(|entry| entry.session_id == session_id && entry.state == State::Listed)
        else {
            if inner.early.len() >= MOST_EARLY {
                inner.early.pop_first();
            }
            inner.early.insert(session_id, (reason, closed_at_ms));
            return;
        };
        if reason == ClosureReason::CloseRequested {
            inner.list.entries.remove(position);
        } else {
            inner.list.entries[position].closed_at_ms = Some(closed_at_ms);
        }
        self.save(&mut inner);
    }

    /// The daemon of boot `boot` has recorded the earlier boot's closures.
    ///
    /// The first start in a new boot freezes the list as the offer: each listed entry whose session
    /// is not in `alive` is offered. A start in the boot that last used the list freezes nothing,
    /// and neither does the first start on a list no boot has used.
    pub fn begin_boot(&self, boot: &BootIdentity, alive: &BTreeSet<SessionId>) {
        let now = self.clock.now_ms();
        let mut inner = self.lock();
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
        self.save(&mut inner);
    }

    /// The daemon of boot `boot` has recorded the earlier boot's closures: freezes the list as the
    /// offer, and from here on removes what falls due.
    pub fn begin(self: &Arc<Self>, boot: &BootIdentity, alive: &BTreeSet<SessionId>) {
        self.begin_boot(boot, alive);
        let weak = Arc::downgrade(self);
        // Owned by the list: it ends with the list, or with the daemon's runtime.
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SWEEP_PERIOD).await;
                let Some(restore) = weak.upgrade() else {
                    return;
                };
                restore.sweep();
            }
        });
    }

    /// Removes what has fallen due: an entry closed ten minutes ago by a close that nobody asked
    /// for, when this daemon ran at that moment, and an offered entry seven days after it was
    /// offered.
    pub fn sweep(&self) {
        let now = self.clock.now_ms();
        let started = self.started_ms;
        let mut inner = self.lock();
        let before = inner.list.entries.len();
        inner.list.entries.retain(|entry| match entry.state {
            State::Listed => entry.closed_at_ms.is_none_or(|closed| {
                let due = closed.saturating_add(GRACE_MS);
                now < due || due < started
            }),
            State::Offered | State::Restored | State::Dismissed => entry
                .offered_at_ms
                .is_none_or(|offered| now < offered.saturating_add(OFFER_LIFE_MS)),
        });
        if inner.list.entries.len() != before {
            self.save(&mut inner);
        }
    }

    /// The entries that a restart closed and the person has not yet seen through, by order: those
    /// offered, and those since marked, which stay to show their result.
    #[must_use]
    pub fn offer(&self) -> Vec<Entry> {
        let now = self.clock.now_ms();
        let mut offered: Vec<Entry> = self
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
    pub fn mark(&self, session_id: SessionId, mark: Mark) -> bool {
        let mut inner = self.lock();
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
        self.save(&mut inner);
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
        folder::check_within(&self.probe, &self.threads, asked, host_has_desktop, budget).await
    }
}

/// The folder a look found, in the form the list keeps.
fn folder_of(look: &Look) -> Option<Folder> {
    let Look::Present { real, .. } = look else {
        return None;
    };
    let path = real.to_str().filter(|path| record::path_is_kept(path))?;
    let (volume, file_id) = folder::identity_of(look);
    Some(Folder {
        path: path.to_owned(),
        volume,
        file_id,
    })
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
