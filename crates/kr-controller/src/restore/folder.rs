//! A saved folder against the folder as it is now.
//!
//! Looking at a folder opens it, and a folder on a mount that has stopped answering holds the
//! thread that looks for as long as the mount stays silent. So every look runs on a thread that
//! nothing waits for, and the number of threads that silent mounts may hold is bounded. A set of
//! looks takes at most that many threads, and each takes the next entry once its look has
//! returned, so an entry is looked at whenever a thread is free to take it. The set is given one
//! time limit as a whole: no look is given out after it, an answer that returned after it is not
//! taken, and an entry that has no answer by then is "cannot check".
//!
//! The checks of the offer and the sweep of the shells' folders run their reads the same way, on
//! the one runner that holds this bound ([`run_within`]); the sweep takes a place only while fewer
//! than half of them are held.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kr_ipc::working_directory::WorkingDirectory;
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::SessionId;

use super::Clock;
use super::record::Folder;

/// What a look at a path found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Look {
    /// The path is there.
    Present {
        /// The path with every link resolved.
        real: PathBuf,
        /// The number the kernel gives the volume in this boot. It says nothing across a restart
        /// and is never kept or compared.
        device: u64,
        /// The identity of the volume, where it could be read.
        volume: Option<String>,
        /// The object's number on the volume, where it could be read.
        file_id: Option<u64>,
    },
    /// The path, or a folder above it, is not there, or the path is not a folder.
    Missing,
    /// The path could not be looked at for any other reason.
    Unreadable,
}

/// What the host's file system and mounts say. Every call can wait as long as a mount takes to
/// answer, so none is made on a thread that must not wait.
pub trait Probe: Send + Sync + 'static {
    /// Looks at a path.
    fn look(&self, path: &Path) -> Look;

    /// Whether a volume of this identity is mounted now, or nothing where that cannot be told: the
    /// table of mounts could not be read whole, or two mounted volumes show the identity.
    fn mounted(&self, volume: &str) -> Option<bool>;

    /// The folder that the process of this identity works in, as the kernel keeps it, or nothing
    /// where it is no longer that process or the platform keeps no such record. It waits for no
    /// mount, but it is read on the thread of a look all the same.
    fn working_directory(&self, process: &ProcessStartIdentity) -> Option<WorkingDirectory>;
}

/// The host's own file system.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemProbe;

impl Probe for SystemProbe {
    fn look(&self, path: &Path) -> Look {
        use std::io::ErrorKind;

        let real = match std::fs::canonicalize(path) {
            Ok(real) => real,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Look::Missing;
            }
            Err(_) => return Look::Unreadable,
        };
        let Ok(metadata) = std::fs::metadata(&real) else {
            return Look::Unreadable;
        };
        // A path that is a file, a socket or a device is no folder to start a session in.
        if !metadata.is_dir() {
            return Look::Missing;
        }
        let volume = kr_ipc::volume::volume_of(&real)
            .ok()
            .map(|volume| volume.as_str().to_owned());
        let (device, file_id) = numbers(&metadata);
        Look::Present {
            real,
            device,
            volume,
            file_id,
        }
    }

    fn mounted(&self, volume: &str) -> Option<bool> {
        let mounted = kr_ipc::volume::mounted_volumes().ok()?;
        mounted_answer(&mounted, volume)
    }

    fn working_directory(&self, process: &ProcessStartIdentity) -> Option<WorkingDirectory> {
        kr_ipc::working_directory::of_process(process)
    }
}

/// What a table of mounts says of one volume: yes where exactly one volume shows the identity, no
/// only where the whole table was read and none shows it, and nothing otherwise. Two volumes that
/// show one identity (a disk that was cloned) cannot be told apart by it, and a table that was cut
/// or read in part proves nothing of what is not on it.
#[must_use]
pub fn mounted_answer(mounted: &kr_ipc::volume::Mounted, volume: &str) -> Option<bool> {
    match mounted.shown(volume) {
        0 => mounted.is_whole().then_some(false),
        1 => Some(true),
        _ => None,
    }
}

#[cfg(unix)]
fn numbers(metadata: &std::fs::Metadata) -> (u64, Option<u64>) {
    use std::os::unix::fs::MetadataExt as _;

    (metadata.dev(), Some(metadata.ino()))
}

#[cfg(not(unix))]
fn numbers(_metadata: &std::fs::Metadata) -> (u64, Option<u64>) {
    (0, None)
}

/// The parts of a look that are kept and compared across boots: the volume's identity and the
/// folder's number on it. The device number is not one of them.
#[must_use]
pub fn identity_of(look: &Look) -> (Option<String>, Option<u64>) {
    match look {
        // An identity of all zeros is none: the volume carries nothing that tells it from another.
        Look::Present {
            volume, file_id, ..
        } => (
            volume
                .clone()
                .filter(|volume| kr_ipc::volume::VolumeId::new(volume).is_some()),
            *file_id,
        ),
        Look::Missing | Look::Unreadable => (None, None),
    }
}

/// The answer to whether a saved folder is as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The path holds the folder that was saved.
    Same,
    /// The folder's volume is not mounted. An external disk mounts at login, so this can change.
    NotThereYet,
    /// The volume is mounted and the path is not there.
    Gone,
    /// The path holds another folder.
    Replaced,
    /// Some part of the folder, its volume or the answer did not come, in time or at all.
    CannotCheck,
}

/// A saved entry to check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asked {
    /// The session the entry is of.
    pub session_id: SessionId,
    /// The folder the entry saved.
    pub folder: Option<Folder>,
    /// Whether the session is bound to a desktop, which the host reads from the session's recorded
    /// create.
    pub needs_desktop: bool,
}

/// Compares one saved folder with what the file system says now.
#[must_use]
pub fn answer_for(probe: &dyn Probe, saved: &Folder) -> Answer {
    let saved_volume = saved
        .volume
        .as_deref()
        .filter(|volume| kr_ipc::volume::VolumeId::new(volume).is_some());
    let (Some(volume), Some(file_id)) = (saved_volume, saved.file_id) else {
        return Answer::CannotCheck;
    };
    let look = probe.look(Path::new(&saved.path));
    let (found_volume, found_id) = identity_of(&look);
    match look {
        Look::Unreadable => Answer::CannotCheck,
        Look::Missing => match probe.mounted(volume) {
            Some(true) => Answer::Gone,
            Some(false) => Answer::NotThereYet,
            None => Answer::CannotCheck,
        },
        Look::Present { real, .. } => {
            let (Some(found_volume), Some(found_id)) = (found_volume, found_id) else {
                return Answer::CannotCheck;
            };
            if found_volume == volume {
                // The same identity on the path is the same volume only where one mounted volume
                // shows it: two that do cannot be told apart, and neither can a table that proves
                // nothing.
                if probe.mounted(volume) != Some(true) {
                    return Answer::CannotCheck;
                }
                if found_id == file_id && real == Path::new(&saved.path) {
                    Answer::Same
                } else {
                    Answer::Replaced
                }
            } else {
                // Another volume under the path: this one is the answer when the saved volume is
                // not mounted at all, as a mount point's empty folder is, and another folder when
                // it is mounted somewhere else.
                match probe.mounted(volume) {
                    Some(false) => Answer::NotThereYet,
                    Some(true) => Answer::Replaced,
                    None => Answer::CannotCheck,
                }
            }
        }
    }
}

/// The count of threads that looks may hold, and the bound on it.
#[derive(Debug)]
pub struct Threads {
    live: Arc<AtomicUsize>,
    most: usize,
}

/// One thread's place among the bound. It is given back when the thread's look returns, and not
/// before: a look on a mount that never answers keeps its place.
#[derive(Debug)]
pub struct Place(Arc<AtomicUsize>);

impl Threads {
    /// A count with room for `most` threads.
    #[must_use]
    pub fn new(most: usize) -> Self {
        Self {
            live: Arc::new(AtomicUsize::new(0)),
            most,
        }
    }

    /// Takes a place, or nothing where the bound is reached.
    #[must_use]
    pub fn take(&self) -> Option<Place> {
        self.take_below(self.most)
    }

    /// Takes a place only while fewer than `held` places are taken, and never past the bound. The
    /// sweep of the shells' folders takes its places this way, so that it leaves some for the look
    /// at a new session's folder.
    #[must_use]
    pub fn take_below(&self, held: usize) -> Option<Place> {
        let held = held.min(self.most);
        let taken = self
            .live
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                (live < held).then_some(live + 1)
            })
            .is_ok();
        taken.then(|| Place(Arc::clone(&self.live)))
    }

    /// The most places there are.
    #[must_use]
    pub const fn most(&self) -> usize {
        self.most
    }

    /// How many threads hold a place now.
    #[must_use]
    pub fn live(&self) -> usize {
        self.live.load(Ordering::Acquire)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One piece of work for a thread of the looks: a read that may wait for a mount.
pub trait Job: Send + Sync + 'static {
    /// What the job gives back.
    type Output: Send + 'static;

    /// Does the job. It is called on a thread of its own, once.
    fn run(&self) -> Self::Output;
}

/// The jobs that a set takes from, one after another.
struct Work<J> {
    /// The jobs, in the order they are given out.
    jobs: Vec<J>,
    /// The position in `jobs` of the next one to give out.
    next: AtomicUsize,
}

/// A job's output on its way back: the job's position, the output, and the reading of the boot's
/// clock at which the job returned.
type Arrival<O> = (usize, O, u64);

/// Runs `jobs` on threads that nothing waits for, all under one time limit, and gives back the
/// output of each job that returned in time, in the order of `jobs`.
///
/// At most as many threads are started as there are jobs and places, and a place is taken only
/// while fewer than `held` places are taken (never past the bound on threads). Each thread takes
/// the next job when its job returns. The limit is read when a job is given out and again at the
/// time an output returned: a job is not given out after it, and an output that returned after it
/// is not taken. No thread is started once every job is taken or the limit has passed. The wait for
/// outputs runs on the runtime's clock, which may not count the time a machine is suspended, so a
/// set can end late by that time; an output that returned after the limit is still refused. A job
/// that has no output by the end of `budget`, and every job where no thread could be started (each
/// place is held by a job that has not returned), gives none.
pub async fn run_within<J: Job>(
    threads: &Threads,
    clock: &Arc<dyn Clock>,
    name: &'static str,
    jobs: Vec<J>,
    held: usize,
    budget: Duration,
) -> Vec<Option<J::Output>> {
    let deadline = tokio::time::Instant::now() + budget;
    let deadline_ms = clock
        .boot_ms()
        .saturating_add(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX));
    let mut outputs: Vec<Option<J::Output>> = jobs.iter().map(|_| None).collect();
    let work = Arc::new(Work {
        jobs,
        next: AtomicUsize::new(0),
    });
    let (answers, mut arrivals) = tokio::sync::mpsc::unbounded_channel::<Arrival<J::Output>>();
    // No more threads than jobs, and no more than the places that are free. No thread is started
    // once the jobs are all taken or the boot's clock has passed the deadline: it could find
    // nothing to do.
    for _ in 0..work.jobs.len() {
        if work.next.load(Ordering::Acquire) >= work.jobs.len() || clock.boot_ms() > deadline_ms {
            break;
        }
        let Some(place) = threads.take_below(held) else {
            break;
        };
        let clock = Arc::clone(clock);
        let (work, answers) = (Arc::clone(&work), answers.clone());
        let started = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let _place = place;
                while clock.boot_ms() <= deadline_ms {
                    let position = work.next.fetch_add(1, Ordering::AcqRel);
                    let Some(job) = work.jobs.get(position) else {
                        break;
                    };
                    let output = job.run();
                    if answers.send((position, output, clock.boot_ms())).is_err() {
                        break;
                    }
                }
            });
        if started.is_err() {
            break;
        }
    }
    drop(answers);
    let mut arrived = 0_usize;
    while arrived < work.jobs.len() {
        match tokio::time::timeout_at(deadline, arrivals.recv()).await {
            Ok(Some((position, output, returned_ms))) => {
                arrived += 1;
                if returned_ms <= deadline_ms {
                    outputs[position] = Some(output);
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    outputs
}

/// One saved folder to look at again.
struct Check {
    probe: Arc<dyn Probe>,
    folder: Folder,
}

impl Job for Check {
    type Output = Answer;

    fn run(&self) -> Answer {
        answer_for(&*self.probe, &self.folder)
    }
}

/// Checks `asked` against the file system, all under one time limit.
///
/// An entry bound to a desktop on a host with none answers "not there yet" without a look, as an
/// entry on a volume that is not mounted does. The rest are looked at by at most as many threads as
/// there are places among the bound on threads, and each thread takes the next entry when its look
/// returns. The limit is read when a look is given out and again at the time an answer returned: a
/// look is not given out after it, and an answer that returned after it is not taken. No thread is
/// started once every entry is taken or the limit has passed. The wait for answers runs on the
/// runtime's clock, which may not count the time a machine is suspended, so a check can end late by
/// that time; an answer that returned after the limit is still refused. An entry that has no answer
/// by the end of `budget`, one whose folder is not fully known, and every entry where no thread
/// could be started (each place is held by a look that has not returned) answer "cannot check".
pub async fn check_within(
    probe: &Arc<dyn Probe>,
    threads: &Threads,
    clock: &Arc<dyn Clock>,
    asked: &[Asked],
    host_has_desktop: bool,
    budget: Duration,
) -> Vec<(SessionId, Answer)> {
    let mut results: Vec<(SessionId, Answer)> = asked
        .iter()
        .map(|entry| (entry.session_id, Answer::CannotCheck))
        .collect();
    let mut positions = Vec::new();
    let mut jobs = Vec::new();
    for (index, entry) in asked.iter().enumerate() {
        if entry.needs_desktop && !host_has_desktop {
            results[index].1 = Answer::NotThereYet;
        } else if let Some(folder) = &entry.folder {
            positions.push(index);
            jobs.push(Check {
                probe: Arc::clone(probe),
                folder: folder.clone(),
            });
        }
    }
    let answers = run_within(
        threads,
        clock,
        "kr-restore-check",
        jobs,
        threads.most(),
        budget,
    )
    .await;
    for (index, answer) in positions.into_iter().zip(answers) {
        if let Some(answer) = answer {
            results[index].1 = answer;
        }
    }
    results
}
