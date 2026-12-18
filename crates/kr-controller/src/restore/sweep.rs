//! The sweep of the shells' folders: where each listed session's root shell stands now.
//!
//! Every thirty seconds, after the removal of what has fallen due, the sweep reads the folder of
//! each live listed session's root process from the system's own record and keeps it as the entry's
//! last folder where it differs from the folder the session started in. It is the only writer of
//! last folders.
//!
//! * **The set.** The entries that are listed, have no close time and have a root identity (given
//!   at the session's create, or taken from the worker's kept description at a start in the same
//!   boot). It is empty while privacy mode is on, while a change of privacy mode is under way, and
//!   on a host that writes no list. It is taken in a different place each sweep, so that a set too
//!   large for its bound is not always cut at the same end.
//! * **The reads.** Each runs on a thread of the folder looks under the one bound of
//!   [`super::folder::run_within`]: the kernel's read of the process's folder, and a look at the
//!   path it gave only where the reading differs from the one remembered for that session. The
//!   remembered reading is the path, the device and the file number, all three: a folder made
//!   again at the same path has a new number and reads as new. A session has none until a look has
//!   answered, so the first reading of a session is always looked at. A look that could not be
//!   made, or returned late, leaves the remembered reading as it was and is made again at the next
//!   sweep. A session has one read at a time: while a mount holds its look, the next sweep starts
//!   no second one, and the read holds one place. The sweep takes a place only while fewer than
//!   half of the places are held, so a stalled share cannot starve the look at a new session's
//!   folder.
//! * **Agreement.** The path that the system gives can name another folder than the one it holds
//!   (a folder removed under the shell, a path cut short, a mount that was detached). The list
//!   keeps a folder only where the look at that path found the same device (compared as
//!   [`kr_ipc::working_directory::same_device`] says) and the same file number: the numbers
//!   decide, and the spelling of the two paths does not. The list keeps the look's real path. A
//!   folder that disagrees, or that the list cannot keep, is not read, and the entry keeps its
//!   earlier last folder.
//! * **The entry.** A look that agrees sets the last folder, and sets none where the folder is the
//!   one the session started in (path and identity), so a shell that went away and came back has
//!   none. A missing folder, an unreadable one and a disagreement leave the entry as it was. The
//!   start folder is never touched.
//! * **The apply.** All results of one sweep are applied under the list's one lock and make one
//!   snapshot, and none where nothing moved. A result whose read began under another generation of
//!   privacy mode is dropped, whatever state it ended in: the generation is compared under the
//!   list's lock, where privacy mode's own clear also runs, after the generation has moved.
//! * **The generation.** Each read compares the generation of privacy mode with the one the sweep
//!   began under before it asks the system for the folder, and again before it looks at the path
//!   the system gave. A thread that waited on a mount, or that takes its next read after privacy
//!   mode took effect, begins no read of a folder and makes no look. A read holds no remembered
//!   path while it waits: it compares the reading with the list's own once the system has answered.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use kr_ipc::working_directory::{WorkingDirectory, same_device};
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::SessionId;

use super::folder::{self, Job, Look};
use super::record::{self, Folder};
use super::{Restore, Shared, State};

/// A listed session's root process, and what the sweep last read of its folder.
pub(super) struct Rooted {
    pub(super) identity: ProcessStartIdentity,
    pub(super) remembered: Option<Remembered>,
}

/// The reading of a process's folder that a look has answered for: the path the system gave, and
/// the device and the file number.
#[derive(Clone)]
pub(super) struct Remembered {
    path: Option<PathBuf>,
    device: u64,
    file_id: u64,
}

impl Remembered {
    fn of(read: &WorkingDirectory) -> Self {
        Self {
            path: read.path.clone(),
            device: read.device,
            file_id: read.file_id,
        }
    }

    /// Whether the system gives the same folder again: the same path, device and file number.
    fn is(&self, read: &WorkingDirectory) -> bool {
        self.path == read.path
            && same_device(self.device, read.device)
            && self.file_id == read.file_id
    }
}

/// What a look at a path that the system gave found, against what the system holds.
enum Found {
    /// The folder, in the form the list keeps.
    Folder(Folder),
    /// The path is no folder now.
    Missing,
    /// The path names another folder than the one the process works in, or one the list cannot
    /// keep.
    Disagrees,
}

/// A look that answered, with the reading it answered for.
struct Looked {
    reading: Remembered,
    found: Found,
}

/// The folder that a look at the system's path found, where it is the folder the system names: the
/// same device and the same file number, and a path the list keeps.
///
/// The numbers decide. The look was made at the path the system gave, so where its numbers are the
/// system's own the folder is the one the shell is in, whatever the two paths are spelt as (a link
/// in the system's path, a form of the path that the system spells another way). The list keeps the
/// look's real path.
pub(super) fn agreed(read: &WorkingDirectory, look: &Look) -> Option<Folder> {
    let Look::Present {
        real,
        device,
        file_id,
        ..
    } = look
    else {
        return None;
    };
    if !same_device(*device, read.device) || *file_id != Some(read.file_id) {
        return None;
    }
    let path = real.to_str().filter(|path| record::path_is_kept(path))?;
    let (volume, file_id) = folder::identity_of(look);
    Some(Folder {
        path: path.to_owned(),
        volume,
        file_id,
    })
}

/// A session whose read has begun on a thread. Its drop, where the read returns, frees the session
/// for the next sweep.
struct InFlight {
    shared: Arc<Shared>,
    session_id: SessionId,
}

impl InFlight {
    fn enter(shared: &Arc<Shared>, session_id: SessionId) -> Self {
        shared.lock().reading.insert(session_id);
        Self {
            shared: Arc::clone(shared),
            session_id,
        }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.shared.lock().reading.remove(&self.session_id);
    }
}

/// One session's read: the system's record of its root process's folder and, where that differs
/// from what was remembered, a look at it.
///
/// The job holds no remembered path: it compares the reading with the list's own once the system
/// has answered, so a thread that waits on a stalled mount keeps no folder of an earlier reading.
struct ReadJob {
    shared: Arc<Shared>,
    session_id: SessionId,
    identity: ProcessStartIdentity,
    /// The generation of privacy mode that the sweep began under.
    generation: u64,
}

impl ReadJob {
    /// Whether privacy mode has begun a change since the sweep began.
    fn is_overtaken(&self) -> bool {
        self.shared.privacy.generation_now() != self.generation
    }
}

impl Job for ReadJob {
    type Output = Option<Looked>;

    fn run(&self) -> Option<Looked> {
        // A thread that waited on a mount takes its next job after privacy mode may have taken
        // effect: no read of a folder begins then.
        if self.is_overtaken() {
            return None;
        }
        let _frees = InFlight::enter(&self.shared, self.session_id);
        let read = self.shared.probe.working_directory(&self.identity)?;
        if self
            .shared
            .remembers(self.session_id, &self.identity, &read)
        {
            return None;
        }
        let reading = Remembered::of(&read);
        let Some(path) = read.path.as_deref() else {
            return Some(Looked {
                reading,
                found: Found::Disagrees,
            });
        };
        // The read itself may have waited while privacy mode took effect: no look at the path it
        // gave is made then.
        if self.is_overtaken() {
            return None;
        }
        let found = match self.shared.probe.look(path) {
            // A look that could not be made says nothing: the reading is not remembered, and the
            // next sweep looks again.
            Look::Unreadable => return None,
            Look::Missing => Found::Missing,
            present @ Look::Present { .. } => {
                agreed(&read, &present).map_or(Found::Disagrees, Found::Folder)
            }
        };
        Some(Looked { reading, found })
    }
}

/// A session that a sweep reads.
struct Due {
    session_id: SessionId,
    identity: ProcessStartIdentity,
}

impl Restore {
    /// A session's root process has been reported: the sweep reads its folder from now on.
    ///
    /// The identity is kept in memory only. A session that has no entry (the list was full, or the
    /// session was closed before its entry) is not read. A second call with the same identity
    /// changes nothing; another identity replaces the first and forgets what was read of it.
    pub fn rooted(&self, session_id: SessionId, identity: ProcessStartIdentity) {
        let mut inner = self.shared.lock();
        if !inner
            .list
            .entries
            .iter()
            .any(|entry| entry.session_id == session_id)
        {
            return;
        }
        match inner.roots.get_mut(&session_id) {
            Some(root) if root.identity == identity => {}
            Some(root) => {
                root.identity = identity;
                root.remembered = None;
            }
            None => {
                inner.roots.insert(
                    session_id,
                    Rooted {
                        identity,
                        remembered: None,
                    },
                );
            }
        }
    }
}

impl Shared {
    /// Reads the folder of each listed session's root shell and keeps the ones that moved, once.
    ///
    /// Nothing is read while privacy mode is on or a change of it is under way, and a result that
    /// began under another generation of it is dropped.
    pub(super) async fn read_folders(self: &Arc<Self>) {
        let generation = {
            let Some(reading) = self.privacy.try_reading() else {
                return;
            };
            let published = reading.published();
            if published.private {
                return;
            }
            published.generation.get()
        };
        let due = self.due();
        if due.is_empty() {
            return;
        }
        let (keys, jobs): (Vec<_>, Vec<_>) = due
            .into_iter()
            .map(|due| {
                (
                    (due.session_id, due.identity.clone()),
                    ReadJob {
                        shared: Arc::clone(self),
                        session_id: due.session_id,
                        identity: due.identity,
                        generation,
                    },
                )
            })
            .unzip();
        let outputs = folder::run_within(
            &self.threads,
            &self.clock,
            "kr-restore-sweep",
            jobs,
            self.threads.most().div_ceil(2),
            self.sweep_bound,
        )
        .await;
        let reads = keys
            .into_iter()
            .zip(outputs)
            .filter_map(|((session_id, identity), output)| Some((session_id, identity, output??)))
            .collect();
        self.apply(generation, reads);
    }

    /// The sessions to read now, from a different place in the order each time.
    fn due(&self) -> Vec<Due> {
        let mut guard = self.lock();
        let inner = &mut *guard;
        if !self.writes {
            return Vec::new();
        }
        let mut due: Vec<Due> = inner
            .list
            .entries
            .iter()
            .filter(|entry| entry.state == State::Listed && entry.closed_at_ms.is_none())
            .filter(|entry| !inner.reading.contains(&entry.session_id))
            .filter_map(|entry| {
                let root = inner.roots.get(&entry.session_id)?;
                Some(Due {
                    session_id: entry.session_id,
                    identity: root.identity.clone(),
                })
            })
            .collect();
        if !due.is_empty() {
            let turn = inner.sweep_turn % due.len();
            due.rotate_left(turn);
            inner.sweep_turn = inner.sweep_turn.wrapping_add(1);
        }
        due
    }

    /// Whether the list remembers this very reading for the session's root process: the same path,
    /// device and file number. It is compared under the list's lock, so the caller holds no copy of
    /// the list's path.
    fn remembers(
        &self,
        session_id: SessionId,
        identity: &ProcessStartIdentity,
        read: &WorkingDirectory,
    ) -> bool {
        self.lock().roots.get(&session_id).is_some_and(|root| {
            root.identity == *identity && root.remembered.as_ref().is_some_and(|seen| seen.is(read))
        })
    }

    /// Puts what the reads found into the entries, under the list's lock, with one snapshot where
    /// any entry moved.
    fn apply(&self, generation: u64, reads: Vec<(SessionId, ProcessStartIdentity, Looked)>) {
        let mut guard = self.lock();
        // Compared under the lock that privacy mode's clear also takes, which it takes only after
        // the generation has moved: a result of an older generation never lands after the clear.
        if self.privacy.generation_now() != generation {
            return;
        }
        let inner = &mut *guard;
        let mut moved = false;
        for (session_id, identity, looked) in reads {
            let Some(root) = inner
                .roots
                .get_mut(&session_id)
                .filter(|root| root.identity == identity)
            else {
                continue;
            };
            root.remembered = Some(looked.reading);
            let Some(entry) = inner.list.entries.iter_mut().find(|entry| {
                entry.session_id == session_id
                    && entry.state == State::Listed
                    && entry.closed_at_ms.is_none()
            }) else {
                continue;
            };
            if let Found::Folder(found) = looked.found {
                let next = (entry.folder.as_ref() != Some(&found)).then_some(found);
                if entry.last_folder != next {
                    entry.last_folder = next;
                    moved = true;
                }
            }
        }
        if moved {
            self.snapshot(inner);
        }
    }
}

impl super::Inner {
    /// Forgets the root identity of each session that has no listed entry without a close time.
    pub(super) fn forget_unlisted(&mut self) {
        let listed: BTreeSet<SessionId> = self
            .list
            .entries
            .iter()
            .filter(|entry| entry.state == State::Listed && entry.closed_at_ms.is_none())
            .map(|entry| entry.session_id)
            .collect();
        self.roots
            .retain(|session_id, _| listed.contains(session_id));
    }

    /// Forgets every remembered reading, so that a shell that did not move is looked at again at the
    /// first sweep after privacy mode goes off.
    pub(super) fn forget_readings(&mut self) {
        for root in self.roots.values_mut() {
            root.remembered = None;
        }
    }
}
