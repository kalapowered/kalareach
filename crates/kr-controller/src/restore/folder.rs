//! A saved folder against the folder as it is now.
//!
//! Looking at a folder opens it, and a folder on a mount that has stopped answering holds the
//! thread that looks for as long as the mount stays silent. So every look runs on a thread of its
//! own that nothing waits for, a set of looks is given one time limit as a whole, a look that has
//! not answered by then is "cannot check", and the number of threads that silent mounts may hold
//! is bounded: past it, a look is not started and answers "cannot check" at once.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use kr_protocol::ids::SessionId;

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
    /// The path, or a folder above it, is not there.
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
        let taken = self
            .live
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                (live < self.most).then_some(live + 1)
            })
            .is_ok();
        taken.then(|| Place(Arc::clone(&self.live)))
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

/// Checks `asked` against the file system, all under one time limit.
///
/// An entry bound to a desktop on a host with none answers "not there yet" without a look, as an
/// entry on a volume that is not mounted does. An answer that has not come by the end of `budget`,
/// a look that could not be started because the bound on threads was reached, and an entry whose
/// folder is not fully known all answer "cannot check".
pub async fn check_within(
    probe: &Arc<dyn Probe>,
    threads: &Threads,
    asked: &[Asked],
    host_has_desktop: bool,
    budget: Duration,
) -> Vec<(SessionId, Answer)> {
    let deadline = tokio::time::Instant::now() + budget;
    let (answers, mut arrivals) = tokio::sync::mpsc::unbounded_channel();
    let mut results: Vec<(SessionId, Answer)> = asked
        .iter()
        .map(|entry| (entry.session_id, Answer::CannotCheck))
        .collect();
    let mut pending = 0_usize;
    for (index, entry) in asked.iter().enumerate() {
        if entry.needs_desktop && !host_has_desktop {
            results[index].1 = Answer::NotThereYet;
            continue;
        }
        let Some(folder) = entry.folder.clone() else {
            continue;
        };
        let Some(place) = threads.take() else {
            continue;
        };
        let (probe, answers) = (Arc::clone(probe), answers.clone());
        let started = std::thread::Builder::new()
            .name("kr-restore-check".to_owned())
            .spawn(move || {
                let _place = place;
                let answer = answer_for(&*probe, &folder);
                let _ = answers.send((index, answer));
            });
        if started.is_ok() {
            pending += 1;
        }
    }
    drop(answers);
    while pending > 0 {
        match tokio::time::timeout_at(deadline, arrivals.recv()).await {
            Ok(Some((index, answer))) => {
                results[index].1 = answer;
                pending -= 1;
            }
            Ok(None) | Err(_) => break,
        }
    }
    results
}
