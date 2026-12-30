// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A request with a key is done once. A phone that lost the connection sends it again and gets the
//! first reply, also after the main process restarted. One that comes too late for the person who
//! asked isn't begun.
//!
//! The file gets one line when a request starts, and one with its reply.

use crate::hub::now;
use crate::system;
use kr_wire::{Got, Why};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::future::Future;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, sleep};

const KEEP_FOR: u64 = 24 * 60 * 60 * 1000;
// Presses and scrolls count too, and those of one phone must not push out the message that
// another one is still to send again.
const KEEP: usize = 10_000;
/// The shortest time between two tries to write all of it to a disk that doesn't take it.
const AGAIN: Duration = Duration::from_secs(2);

/// The phone's key and the request's.
type Id = (String, String);

#[derive(Serialize, Deserialize)]
struct Line {
    phone: String,
    key: String,
    at: u64,
    /// Nothing while it runs, or when its end never got written.
    #[serde(default)]
    got: Option<Got>,
}

enum Entry {
    Running(watch::Receiver<Option<Got>>),
    Done(Got),
}

struct State {
    entries: HashMap<Id, Entry>,
    /// What was read and hasn't begun yet, with when.
    waiting: HashMap<Id, Instant>,
    /// Oldest first, with when each was asked.
    order: VecDeque<(u64, Id)>,
    path: PathBuf,
    /// None when the last write failed. The next one writes all of it.
    file: Option<File>,
    /// When that was tried last in vain.
    failed: Option<Instant>,
    /// Somebody tries again until the disk takes it.
    tries: bool,
    /// What is there couldn't be read, so it isn't written over.
    keeps_off: bool,
    lines: usize,
}

pub struct Once {
    state: Arc<Mutex<State>>,
}

impl Once {
    pub fn load(path: PathBuf) -> Once {
        let read = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => Some(Vec::new()),
            Err(error) => {
                tracing::error!("can't read {}: {error}", path.display());
                None
            }
        };
        let mut found: HashMap<Id, (u64, Option<Got>)> = HashMap::new();
        for line in read.iter().flat_map(|bytes| bytes.split(|byte| *byte == b'\n')) {
            // The last line can be cut short.
            if let Ok(line) = serde_json::from_slice::<Line>(line) {
                found.insert((line.phone, line.key), (line.at, line.got));
            }
        }
        let mut found: Vec<_> =
            found.into_iter().filter(|(_, (at, _))| now().saturating_sub(*at) < KEEP_FOR).collect();
        found.sort_by_key(|(_, (at, _))| *at);
        let skip = found.len().saturating_sub(KEEP);
        let mut state = State {
            entries: HashMap::new(),
            waiting: HashMap::new(),
            order: VecDeque::new(),
            path,
            file: None,
            failed: None,
            tries: false,
            keeps_off: read.is_none(),
            lines: 0,
        };
        for (id, (at, got)) in found.into_iter().skip(skip) {
            state.order.push_back((at, id.clone()));
            state.entries.insert(id, Entry::Done(got.unwrap_or_else(unsure)));
        }
        state.rewrite();
        Once { state: Arc::new(Mutex::new(state)) }
    }

    /// Notes a request that `run` gets later, and says when it was read. That of a phone that came
    /// back was read when its first copy was, which may still wait on the old connection.
    pub fn read(&self, phone: &str, key: &str) -> Instant {
        *lock(&self.state)
            .waiting
            .entry((phone.to_owned(), key.to_owned()))
            .or_insert_with(Instant::now)
    }

    /// Runs `work` for the first request with this key, and gives every later one its reply. The
    /// work goes on when nobody waits for it any more. It is noted before it starts, so that a main
    /// process that is killed in the middle doesn't do it again. It is not begun after `by`.
    pub async fn run(
        &self,
        phone: &str,
        key: &str,
        by: Option<Instant>,
        work: impl Future<Output = Got> + Send + 'static,
    ) -> Got {
        let mut reply = {
            let id = (phone.to_owned(), key.to_owned());
            let mut state = lock(&self.state);
            state.forget_old();
            state.waiting.remove(&id);
            match state.entries.get(&id) {
                Some(Entry::Done(got)) => return got.clone(),
                Some(Entry::Running(reply)) => reply.clone(),
                None if by.is_some_and(|by| by <= Instant::now()) => {
                    // Kept: a copy that still waits here may have a later time by our clock, and
                    // must not be done after the phone was told that nothing was.
                    let at = now();
                    state.entries.insert(id.clone(), Entry::Done(too_late()));
                    state.order.push_back((at, id.clone()));
                    state.append(&id, at, Some(too_late()));
                    note_later(&self.state, &mut state);
                    return too_late();
                }
                None => {
                    let (done, reply) = watch::channel(None);
                    let at = now();
                    state.entries.insert(id.clone(), Entry::Running(reply.clone()));
                    state.order.push_back((at, id.clone()));
                    state.append(&id, at, None);
                    note_later(&self.state, &mut state);
                    let shared = self.state.clone();
                    tokio::spawn(async move {
                        let got = work.await;
                        let mut state = lock(&shared);
                        // Before the line: writing it may rewrite the file from what is here.
                        if let Some(entry) = state.entries.get_mut(&id) {
                            *entry = Entry::Done(got.clone());
                        }
                        state.append(&id, at, Some(got.clone()));
                        note_later(&shared, &mut state);
                        drop(state);
                        done.send_replace(Some(got));
                    });
                    reply
                }
            }
        };
        // The work only ends without a reply if it panicked.
        let got = reply.wait_for(Option::is_some).await.ok().and_then(|got| got.clone());
        got.unwrap_or_else(unsure)
    }
}

pub fn too_late() -> Got {
    crate::agents::no(Why::NotNow, "That got here too late, so nothing was done.")
}

fn unsure() -> Got {
    crate::agents::no(Why::Unsure, "That may not have gone through. Look before you try again.")
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// If the disk didn't take the last notes, tries that again until it does: the next request may come
/// only after a restart, which would know nothing of them.
fn note_later(shared: &Arc<Mutex<State>>, state: &mut State) {
    if state.file.is_some() || state.keeps_off || std::mem::replace(&mut state.tries, true) {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        loop {
            sleep(AGAIN).await;
            let mut state = lock(&shared);
            if state.file.is_none() {
                state.rewrite();
            }
            if state.file.is_some() {
                state.tries = false;
                return;
            }
        }
    });
}

impl State {
    fn forget_old(&mut self) {
        let now = now();
        // One that still runs stays, and what came after it waits with it.
        while self.order.front().is_some_and(|(at, id)| {
            (self.order.len() > KEEP || now.saturating_sub(*at) >= KEEP_FOR)
                && !matches!(self.entries.get(id), Some(Entry::Running(_)))
        }) {
            if let Some((_, id)) = self.order.pop_front() {
                self.entries.remove(&id);
            }
        }
    }

    /// Notes what `entries` has by now too.
    fn append(&mut self, id: &Id, at: u64, got: Option<Got>) {
        let line = Line { phone: id.0.clone(), key: id.1.clone(), at, got };
        if let Some(file) = &mut self.file
            && let Ok(mut json) = serde_json::to_vec(&line)
        {
            json.push(b'\n');
            self.lines += 1;
            if let Err(error) = file.write_all(&json) {
                tracing::warn!("couldn't write {}: {error}", self.path.display());
                // On a full disk there may be half a line now, and the next one would go behind it.
                self.file = None;
            }
        }
        if self.file.is_none() || self.lines > 3 * KEEP {
            self.rewrite();
        }
    }

    /// Writes only what is still kept, and goes on appending to that.
    fn rewrite(&mut self) {
        if self.keeps_off || self.failed.is_some_and(|at| at.elapsed() < AGAIN) {
            return;
        }
        self.failed = None;
        match self.write_new(&self.path.with_extension("new")) {
            Ok((file, lines)) => (self.file, self.lines) = (Some(file), lines),
            Err(error) => {
                tracing::warn!("couldn't write {}: {error}", self.path.display());
                self.failed = Some(Instant::now());
            }
        }
    }

    fn write_new(&self, new: &Path) -> std::io::Result<(File, usize)> {
        let mut file = File::create(new)?;
        system::make_private(new)?;
        let mut out = Vec::new();
        let mut lines = 0;
        for (at, id) in &self.order {
            let got = match self.entries.get(id) {
                Some(Entry::Done(got)) => Some(got.clone()),
                Some(Entry::Running(_)) => None,
                None => continue,
            };
            let line = Line { phone: id.0.clone(), key: id.1.clone(), at: *at, got };
            serde_json::to_writer(&mut out, &line)?;
            out.push(b'\n');
            lines += 1;
        }
        file.write_all(&out)?;
        std::fs::rename(new, &self.path)?;
        Ok((file, lines))
    }
}

#[cfg(test)]
mod tests {
    use super::{AGAIN, Once, lock, too_late};
    use kr_wire::Got;
    use std::fs::File;
    use std::time::Duration;
    use tokio::time::Instant;

    /// Whether a line is done once, also when the main process is another one in between.
    async fn is_noted(once: &Once, file: &std::path::Path, key: &'static str) {
        assert_eq!(once.run("phone", key, None, async { Got::Done }).await, Got::Done);
        let next = Once::load(file.to_owned());
        let got =
            next.run("phone", key, None, async move { unreachable!("{key} ran twice") }).await;
        assert_eq!(got, Got::Done);
    }

    #[tokio::test(start_paused = true)]
    async fn once_the_disk_takes_it_again_every_line_is_noted() {
        let folder = std::env::temp_dir().join(format!("kr-once-full-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let file = folder.join("replies.jsonl");
        // It can't write when it starts, as on a full disk: a folder has the place of the new file.
        let full = folder.join("replies.new");
        std::fs::create_dir(&full).expect("a folder");
        let once = Once::load(file.clone());
        once.run("phone", "unnoted", None, async { Got::Done }).await;
        std::fs::remove_dir(&full).expect("room again");
        tokio::time::advance(AGAIN).await;
        is_noted(&once, &file, "after the start").await;
        // What was asked meanwhile is noted with it.
        is_noted(&once, &file, "unnoted").await;

        // It can't write while it runs.
        lock(&once.state).file = Some(File::open(&file).expect("opened to read"));
        is_noted(&once, &file, "after a failed write").await;

        // The same, and no other request comes before the next main process.
        lock(&once.state).file = Some(File::open(&file).expect("opened to read"));
        std::fs::create_dir(&full).expect("a folder");
        once.run("phone", "last", None, async { Got::Done }).await;
        std::fs::remove_dir(&full).expect("room again");
        tokio::time::sleep(2 * AGAIN).await;
        let next = Once::load(file.clone());
        let got = next.run("phone", "last", None, async { unreachable!("it ran twice") }).await;
        assert_eq!(got, Got::Done);
        std::fs::remove_dir_all(&folder).expect("removed");
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_is_not_written_over() {
        let folder = std::env::temp_dir().join(format!("kr-once-off-{}", std::process::id()));
        // A folder can't be read as a file, like one that belongs to somebody else.
        let file = folder.join("replies.jsonl");
        std::fs::create_dir_all(&file).expect("a folder");
        let once = Once::load(file.clone());
        assert_eq!(once.run("phone", "key", None, async { Got::Done }).await, Got::Done);
        assert_eq!(std::fs::read_dir(&folder).expect("a folder").count(), 1);
        std::fs::remove_dir_all(&folder).expect("removed");
    }

    #[tokio::test]
    async fn what_comes_too_late_is_not_begun_and_what_was_begun_is_still_answered() {
        let folder = std::env::temp_dir().join(format!("kr-once-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let once = Once::load(folder.join("replies.jsonl"));
        let late = Some(Instant::now() - Duration::from_millis(1));
        let got = once.run("phone", "late", late, async { unreachable!("it was begun") }).await;
        assert_eq!(got, too_late());
        // A copy that still waited here comes with time left by our clock, and stays refused.
        let got = once.run("phone", "late", None, async { unreachable!("done after all") }).await;
        assert_eq!(got, too_late());
        assert_eq!(once.run("phone", "in-time", None, async { Got::Done }).await, Got::Done);
        let got = once.run("phone", "in-time", late, async { unreachable!("it ran twice") }).await;
        assert_eq!(got, Got::Done);
        std::fs::remove_dir_all(&folder).expect("removed");
    }
}
