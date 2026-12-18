//! The one writer of the list's file.
//!
//! No path that changes the list waits for the disk. A change is made in memory, and a snapshot of
//! the whole list is put into the outbox, which holds the newest snapshot and no other: one that a
//! newer snapshot has overtaken before the writer took it is never written. One thread takes the
//! snapshot and writes it through the [`Store`], with no lock of the list held across the write,
//! the syncs or the rename, so a slow disk delays the file and nothing else.
//!
//! A write that fails is tried again, so that a change the disk refused (the boot's freeze above
//! all, which a daemon makes once in a boot) reaches the file when the disk takes it. The wait
//! before the first new try is [`FIRST_RETRY`] and each further wait doubles, to [`LONGEST_RETRY`]
//! at most. A wait ends at once when a newer snapshot is put, which replaces the one that failed,
//! and when the outbox is stopped, which makes one last try of the snapshot that was waiting for
//! its retry. A write that fails once the outbox has stopped is not tried again. A run of failed
//! writes is said once in the daemon's log, when it begins, and once when a write succeeds again:
//! the tries between say nothing.
//!
//! A write goes through a temporary file that carries the list's name. A stop between the flush of
//! that file and its rename leaves it, with the whole list in it. The start of the daemon removes
//! such files, and so does privacy mode's clear, once the cleared list is written; the removal
//! leaves the files alone while a write is under way, which owns its own.
//!
//! The list owns the thread. When the list is dropped the outbox stops taking snapshots, the
//! thread writes the newest it already holds, and the drop returns when the thread has ended. A
//! snapshot put after that is dropped, so nothing that a thread of the dropped list still holds can
//! write the file.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

/// The wait before the first new try of a write that failed.
const FIRST_RETRY: Duration = Duration::from_secs(1);

/// The longest wait between two tries of a write that fails.
const LONGEST_RETRY: Duration = Duration::from_secs(60);

/// The shortest first wait that a case may ask for, so that a wait of nothing cannot make the
/// writer spin.
#[cfg(any(test, feature = "testing"))]
const SHORTEST_RETRY: Duration = Duration::from_millis(1);

/// Where the bytes of the list go.
pub trait Store: Send + Sync + 'static {
    /// Replaces the file at `path` with `bytes`, durably: a reader sees the old file or the new one.
    ///
    /// # Errors
    ///
    /// Returns why the file could not be replaced.
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String>;

    /// Removes the temporary files that a write of the file at `path` left standing. A stop between
    /// the flush of a write and its rename leaves one, with the whole list in it, last folders
    /// included. It is called where no write is under way.
    ///
    /// # Errors
    ///
    /// Returns why a temporary file could not be removed.
    fn remove_leftovers(&self, path: &Path) -> Result<(), String>;
}

/// The host's own store: an owner-only file, replaced through a temporary one that carries the
/// file's name, so that what a stop leaves can be found and removed.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemStore;

impl Store for SystemStore {
    fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        kr_ipc::paths::write_owner_only_file_with_named_temporary(path, bytes)
            .map_err(|error| error.to_string())
    }

    fn remove_leftovers(&self, path: &Path) -> Result<(), String> {
        // The system's reason names no path.
        kr_ipc::paths::remove_named_temporaries(path).map_err(|error| error.to_string())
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
    /// The number of the newest snapshot whose write ended well. A snapshot that a newer one
    /// overtook before the writer took it is covered by the newer one, so this number is a floor:
    /// the file holds everything up to it.
    written_well: u64,
    /// Why the newest write failed, or why a snapshot could not be made.
    failure: Option<String>,
    /// No snapshot is accepted from now on.
    stopped: bool,
    /// The lines the writer has said in the log, for the cases.
    #[cfg(test)]
    said: Vec<String>,
}

/// Whether the writer's wait before a new try of a write that failed goes on. It ends when a newer
/// snapshot is waiting (that one is taken in the place of the one that failed) and when the outbox
/// has stopped (the snapshot that failed has one last try).
fn retry_wait_goes_on(state: &State) -> bool {
    state.waiting.is_none() && !state.stopped
}

/// The snapshots waiting for the writer, and the writer's loop.
pub struct Outbox {
    path: PathBuf,
    store: Arc<dyn Store>,
    /// The wait before the first new try of a write that failed: [`FIRST_RETRY`] in the host.
    first_retry: Duration,
    state: Mutex<State>,
    changed: Condvar,
    ended: tokio::sync::Notify,
    /// Held by the writer across each write, and by the removal of what a write left standing, so
    /// that the removal never takes the temporary file of a write that is under way. It guards the
    /// disk and nothing in memory: no call that changes the list takes it.
    disk: Mutex<()>,
}

impl Outbox {
    /// An outbox that writes `path` through `store`.
    #[must_use]
    pub fn new(path: PathBuf, store: Arc<dyn Store>) -> Self {
        Self {
            path,
            store,
            first_retry: FIRST_RETRY,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            ended: tokio::sync::Notify::new(),
            disk: Mutex::new(()),
        }
    }

    /// The same outbox with a first wait of its own, which the cases and the suites ask for so that
    /// a retry does not take a second. The wait is at least a millisecond and at most
    /// [`LONGEST_RETRY`]. The host has no such call: its wait is [`FIRST_RETRY`].
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_first_retry(mut self, first: Duration) -> Self {
        self.first_retry = first.clamp(SHORTEST_RETRY, LONGEST_RETRY);
        self
    }

    /// Says a line in the daemon's log.
    fn say(&self, line: &str) {
        eprintln!("kr-controller: {line}");
        #[cfg(test)]
        {
            self.lock().said.push(line.to_owned());
            self.changed.notify_all();
        }
    }

    /// Waits, to a bound, until the writer has said `count` lines, and returns what it has said.
    #[cfg(test)]
    pub fn wait_said(&self, count: usize, bound: Duration) -> Vec<String> {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.lock(), bound, |state| state.said.len() < count)
            .unwrap_or_else(PoisonError::into_inner);
        state.said.clone()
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

    /// The number of the newest snapshot accepted so far, which `wait_written_well` takes.
    #[must_use]
    pub fn made(&self) -> u64 {
        self.lock().made
    }

    /// Waits, to a bound, until a write of snapshot `number` or a newer one has ended well, or the
    /// outbox has stopped. Answers whether the file holds that snapshot. A write that failed does
    /// not count: the writer's number of ended writes moves on a failure too, so it cannot say
    /// that the disk took a change.
    #[must_use]
    pub fn wait_written_well(&self, number: u64, bound: Duration) -> bool {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.lock(), bound, |state| {
                state.written_well < number && !state.stopped
            })
            .unwrap_or_else(PoisonError::into_inner);
        state.written_well >= number
    }

    /// Removes the temporary files that a stop in the middle of an earlier write left beside the
    /// file, through the store. A write that is under way owns its temporary file, so the call
    /// leaves the files alone and says that a write is under way; the caller asks again.
    ///
    /// # Errors
    ///
    /// Returns why the files were not removed, in words that name no folder.
    pub fn remove_leftovers(&self) -> Result<(), String> {
        let _idle = match self.disk.try_lock() {
            Ok(held) => held,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                return Err(
                    "the restore list is being written, so a temporary file that an \
                            earlier write left is not removed yet"
                        .to_owned(),
                );
            }
        };
        self.store.remove_leftovers(&self.path).map_err(|reason| {
            format!("a temporary file of the restore list could not be removed: {reason}")
        })
    }

    /// Removes what an earlier daemon's stop left, before the writer starts, and says in the log
    /// where it could not: the clear of privacy mode asks again and keeps the clear owed.
    pub fn remove_leftovers_at_start(&self) {
        if let Err(reason) = self.remove_leftovers() {
            self.say(&reason);
        }
    }

    /// The writer's loop: takes the newest snapshot and writes it, until the outbox is stopped and
    /// holds none. No lock of the list's state is held while the store writes; the disk's own lock
    /// is, which only the removal of an earlier write's temporary files takes, and without waiting.
    ///
    /// A write that fails is tried again after a wait that doubles from [`FIRST_RETRY`] to
    /// [`LONGEST_RETRY`]. The wait is a wait on the outbox's own condition with that bound, so a
    /// newer snapshot or a stop ends it at once: a newer snapshot is taken in its place, and a stop
    /// lets the snapshot have one last try. A write that fails after the stop is not tried again.
    /// The log hears of a run of failures twice: at its first failure, and when a write succeeds.
    pub fn run(&self) {
        let mut failing = false;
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
            let mut delay = self.first_retry;
            loop {
                let result = {
                    let _writing = self.disk.lock().unwrap_or_else(PoisonError::into_inner);
                    self.store.write(&self.path, &bytes)
                };
                let try_again = {
                    let mut state = self.lock();
                    state.written = number;
                    if result.is_ok() {
                        state.written_well = state.written_well.max(number);
                    }
                    state.failure = result
                        .as_ref()
                        .err()
                        .map(|reason| format!("the restore list was not written: {reason}"));
                    result.is_err() && !state.stopped
                };
                match &result {
                    Err(reason) if !failing => {
                        self.say(&format!("the restore list was not written: {reason}"));
                    }
                    Ok(()) if failing => self.say("the restore list is written again"),
                    _ => {}
                }
                failing = result.is_err();
                self.ended.notify_waiters();
                self.changed.notify_all();
                if !try_again {
                    break;
                }
                let (state, _) = self
                    .changed
                    .wait_timeout_while(self.lock(), delay, |state| retry_wait_goes_on(state))
                    .unwrap_or_else(PoisonError::into_inner);
                if state.waiting.is_some() {
                    break;
                }
                drop(state);
                delay = delay.saturating_mul(2).min(LONGEST_RETRY);
            }
        }
    }

    /// Waits until every snapshot accepted so far has had its write end, well or not, or is
    /// overtaken by one that has.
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The claim of the stop that has no clock to show it: the wait before a new try is a wait on a
    /// condition with a bound of up to a minute, so a wait that a stop failed to end differs from
    /// one that it ended only by how long the writer sleeps, and a case that watches for that ends
    /// at a bound of its own. This one reads the condition the wait is made on, which takes no time.
    #[test]
    fn the_wait_for_a_retry_ends_at_a_stop_and_at_a_newer_snapshot_and_at_nothing_else() {
        let mut state = State::default();
        assert!(
            retry_wait_goes_on(&state),
            "control: with no snapshot waiting and no stop, the wait goes on"
        );

        state.waiting = Some((2, vec![1]));
        assert!(
            !retry_wait_goes_on(&state),
            "a newer snapshot ends the wait, and is taken in the place of the one that failed"
        );

        state.waiting = None;
        state.stopped = true;
        assert!(
            !retry_wait_goes_on(&state),
            "a stop ends the wait, so that the snapshot that failed has one last try"
        );
    }
}
