//! The one writer of the list's file.
//!
//! No path that changes the list waits for the disk. A change is made in memory, and a snapshot of
//! the whole list is put into the outbox, which holds the newest snapshot and no other: one that a
//! newer snapshot has overtaken before the writer took it is never written. One thread takes the
//! snapshot and writes it through the [`Store`], with no lock of the list held across the write,
//! the syncs or the rename, so a slow disk delays the file and nothing else.
//!
//! The list owns the thread. When the list is dropped the outbox stops taking snapshots, the
//! thread writes the newest it already holds, and the drop returns when the thread has ended. A
//! snapshot put after that is dropped, so nothing that a thread of the dropped list still holds can
//! write the file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// Where the bytes of the list go.
pub trait Store: Send + Sync + 'static {
    /// Replaces the file at `path` with `bytes`, durably: a reader sees the old file or the new one.
    ///
    /// # Errors
    ///
    /// Returns why the file could not be replaced.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String>;
}

/// The host's own store: an owner-only file, replaced through a temporary one.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemStore;

impl Store for SystemStore {
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        kr_ipc::paths::write_owner_only_file(path, bytes).map_err(|error| error.to_string())
    }
}

#[derive(Default)]
struct State {
    /// The newest snapshot that the writer has not taken, with its number.
    waiting: Option<(u64, Vec<u8>)>,
    /// The number of the newest snapshot that was accepted.
    made: u64,
    /// The number of the newest snapshot whose write has ended, well or not.
    written: u64,
    /// Why the newest write failed, or why a snapshot could not be made.
    failure: Option<String>,
    /// No snapshot is accepted from now on.
    stopped: bool,
}

/// The snapshots waiting for the writer, and the writer's loop.
pub struct Outbox {
    path: PathBuf,
    store: Arc<dyn Store>,
    state: Mutex<State>,
    changed: Condvar,
    ended: tokio::sync::Notify,
}

impl Outbox {
    /// An outbox that writes `path` through `store`.
    #[must_use]
    pub fn new(path: PathBuf, store: Arc<dyn Store>) -> Self {
        Self {
            path,
            store,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            ended: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Hands over a snapshot. It replaces a snapshot that the writer has not taken yet, and it is
    /// dropped once the outbox has stopped. It never waits for the disk.
    pub fn put(&self, bytes: Vec<u8>) {
        let mut state = self.lock();
        if state.stopped {
            return;
        }
        state.made += 1;
        state.waiting = Some((state.made, bytes));
        drop(state);
        self.changed.notify_all();
    }

    /// Says that a snapshot could not be made. The next write that ends well clears it.
    pub fn fail(&self, reason: &str) {
        self.lock().failure = Some(format!("the restore list was not written: {reason}"));
    }

    /// Stops taking snapshots. The writer writes the one it holds, if any, and ends.
    pub fn stop(&self) {
        self.lock().stopped = true;
        self.changed.notify_all();
    }

    /// Whether the outbox has stopped.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.lock().stopped
    }

    /// Why the file is not as the list is now, where a write or a snapshot failed last.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        self.lock().failure.clone()
    }

    /// The writer's loop: takes the newest snapshot and writes it, until the outbox is stopped and
    /// holds none. No lock is held while the store writes.
    pub fn run(&self) {
        loop {
            let (number, bytes) = {
                let mut state = self.lock();
                loop {
                    if let Some(snapshot) = state.waiting.take() {
                        break snapshot;
                    }
                    if state.stopped {
                        return;
                    }
                    state = self
                        .changed
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            };
            let result = self.store.write(&self.path, &bytes);
            {
                let mut state = self.lock();
                state.written = number;
                state.failure = result
                    .err()
                    .map(|reason| format!("the restore list was not written: {reason}"));
            }
            self.ended.notify_waiters();
        }
    }

    /// Waits until every snapshot accepted so far is written or overtaken by one that is.
    #[cfg(any(test, feature = "testing"))]
    pub async fn settled(&self) {
        let target = self.lock().made;
        loop {
            let ended = self.ended.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if self.lock().written >= target {
                return;
            }
            ended.await;
        }
    }

    /// Waits, to a bound, until the outbox has stopped.
    #[cfg(test)]
    pub fn wait_stopped(&self, bound: std::time::Duration) -> bool {
        let state = self.lock();
        let (state, _) = self
            .changed
            .wait_timeout_while(state, bound, |state| !state.stopped)
            .unwrap_or_else(PoisonError::into_inner);
        state.stopped
    }
}
