//! The restore list as privacy mode sees it.
//!
//! Privacy mode stops the reads of the folders that shells stand in and clears every last folder.
//! The start folder stays, as a session's summary keeps it. The last folder is the same fact as the
//! directory of a session's description, and it goes the same way.
//!
//! The clear has to end and has to be true. It is taken in two steps that privacy mode calls back
//! to back: the fence clears the last folders in memory and puts one snapshot in the outbox, and
//! the removal waits a short while for the writer to have written that snapshot well. Where the
//! disk takes the write in that time the removal answers "done"; where it does not (a disk that is
//! slow, held or refusing) the removal answers "unavailable" with the store's reason, and the host's
//! own schedule asks again. A fence that finds nothing to clear puts no snapshot, so the second
//! round waits for the snapshot the first one made and a retry never asks for a write that it then
//! waits for in vain. The one exception is a file that was refused at the start and that no write
//! has replaced yet: it still holds whatever it held, last folders among it, so the fence puts a
//! snapshot for it. The number that the removal waits for is the newest write that ended well: a
//! write that the disk refused has ended too, and does not say that the file is clear.
//!
//! A list that writes no file (the superuser's, or one that stands on a file of a newer release)
//! has nothing on disk that this host may change. Its removal answers done, and the file keeps
//! whatever last folders it holds: that is the newer release's file and its own to clear.

use std::sync::Arc;
use std::time::Duration;

use kr_worker::privacy::{
    Cancelled, Fenced, KeptExplicitly, PrivacyGeneration, PrivacySubsystem, Removed, Unavailable,
};

use super::{Restore, Shared};

/// How long the removal waits for the writer to have written the clear, before it answers
/// "unavailable" and leaves the clear owed to the host's own schedule.
const CLEAR_WAIT: Duration = Duration::from_secs(2);

/// The list's hook into privacy mode. It holds the list's shared state, so it stays usable for as
/// long as the list lives, and a copy of it is as good as the first.
#[derive(Clone)]
pub struct RestorePrivacy {
    shared: Arc<Shared>,
    wait: Duration,
}

impl std::fmt::Debug for RestorePrivacy {
    // The list holds folders. The hook names nothing it reaches.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RestorePrivacy")
            .finish_non_exhaustive()
    }
}

impl Restore {
    /// The list's hook into privacy mode.
    #[must_use]
    pub fn privacy(&self) -> RestorePrivacy {
        RestorePrivacy {
            shared: Arc::clone(&self.shared),
            wait: CLEAR_WAIT,
        }
    }
}

impl RestorePrivacy {
    /// The same hook with a wait of its own for the writer, so that a case does not take seconds.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }
}

impl PrivacySubsystem for RestorePrivacy {
    fn name(&self) -> &'static str {
        "restore"
    }

    fn fence(&mut self, _generation: PrivacyGeneration) -> Result<Fenced, Unavailable> {
        let mut inner = self.shared.lock();
        // What the sweep remembers of each shell's folder goes too: a shell that does not move
        // while privacy mode stands gets its look at the first sweep after it goes off.
        inner.forget_readings();
        let mut cleared = 0_u64;
        for entry in &mut inner.list.entries {
            if entry.last_folder.take().is_some() {
                cleared = cleared.saturating_add(1);
            }
        }
        // A fence that clears nothing asks for no write: the host's retry takes the whole of
        // privacy mode's steps again, and a snapshot for each would never be waited out. A file
        // that was refused at the start and that no write has replaced yet is the exception: it
        // holds what it held, so the clear is not true until a write replaces it.
        let unreplaced =
            inner.refused.is_some() && self.shared.writes && self.shared.outbox.made() == 0;
        if cleared > 0 || unreplaced {
            self.shared.snapshot(&mut inner);
        }
        Ok(Fenced {
            queues: 0,
            items: cleared,
        })
    }

    fn cancel_undispatched(
        &mut self,
        _generation: PrivacyGeneration,
    ) -> Result<Cancelled, Unavailable> {
        // The list queues no work that a person's content waits in.
        Ok(Cancelled::default())
    }

    fn remove_retained(&mut self, _generation: PrivacyGeneration) -> Result<Removed, Unavailable> {
        if !self.shared.writes {
            return Ok(Removed::default());
        }
        let outbox = &self.shared.outbox;
        if outbox.is_stopped() {
            return Err(Unavailable::new(
                "the restore list is no longer written, so the clear of its last folders cannot \
                 be written",
            ));
        }
        if !outbox.wait_written_well(outbox.made(), self.wait) {
            // The store's own reason where a write failed; the folders are named in neither.
            return Err(Unavailable::new(outbox.failure().unwrap_or_else(|| {
                "the restore list has not been written yet, so its last folders are still in the \
                 file"
                    .to_owned()
            })));
        }
        // The file holds the clear. A temporary file that a stop in the middle of an earlier write
        // left still holds the list as it was, so the clear is not true until that file is gone.
        outbox.remove_leftovers().map_err(Unavailable::new)?;
        Ok(Removed::default())
    }

    fn outstanding(&self) -> Result<u64, Unavailable> {
        Ok(0)
    }

    fn kept(&self) -> Vec<KeptExplicitly> {
        vec![KeptExplicitly {
            what: "the folders sessions started in (the real path, the volume's identity and the \
                   folder's number), with each session's identifier, its place in the order, where \
                   its entry stands and the times it closed and was offered, for restoring them",
            why: "a restore starts a session where the old one started, and a summary keeps that \
                  folder too; privacy mode clears the last folder that a shell was read in, so \
                  the list then holds nothing else of a session",
        }]
    }
}
