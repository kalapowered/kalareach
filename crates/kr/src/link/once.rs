// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A request with a key is done once. A phone that lost the connection sends it again and gets the
//! first reply, also after the main process restarted.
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
use tokio::sync::watch;

const KEEP_FOR: u64 = 24 * 60 * 60 * 1000;
// Presses and scrolls count too, and those of one phone must not push out the message that
// another one is still to send again.
const KEEP: usize = 10_000;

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
    /// Oldest first, with when each was asked.
    order: VecDeque<(u64, Id)>,
    path: PathBuf,
    file: Option<File>,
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
        let mut state =
            State { entries: HashMap::new(), order: VecDeque::new(), path, file: None, lines: 0 };
        for (id, (at, got)) in found.into_iter().skip(skip) {
            state.order.push_back((at, id.clone()));
            state.entries.insert(id, Entry::Done(got.unwrap_or_else(unsure)));
        }
        // A file that couldn't be read is not written over.
        if read.is_some() {
            state.rewrite();
        }
        Once { state: Arc::new(Mutex::new(state)) }
    }

    /// Runs `work` for the first request with this key, and gives every later one its reply. The
    /// work goes on when nobody waits for it any more. It is noted before it starts, so that a main
    /// process that is killed in the middle doesn't do it again.
    pub async fn run(
        &self,
        phone: &str,
        key: &str,
        work: impl Future<Output = Got> + Send + 'static,
    ) -> Got {
        let mut reply = {
            let id = (phone.to_owned(), key.to_owned());
            let mut state = lock(&self.state);
            state.forget_old();
            match state.entries.get(&id) {
                Some(Entry::Done(got)) => return got.clone(),
                Some(Entry::Running(reply)) => reply.clone(),
                None => {
                    let (done, reply) = watch::channel(None);
                    let at = now();
                    state.entries.insert(id.clone(), Entry::Running(reply.clone()));
                    state.order.push_back((at, id.clone()));
                    state.append(&id, at, None);
                    let shared = self.state.clone();
                    tokio::spawn(async move {
                        let got = work.await;
                        let mut state = lock(&shared);
                        // Before the line: writing it may rewrite the file from what is here.
                        if let Some(entry) = state.entries.get_mut(&id) {
                            *entry = Entry::Done(got.clone());
                        }
                        state.append(&id, at, Some(got.clone()));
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

fn unsure() -> Got {
    crate::agents::no(Why::Other, "That may not have gone through. Look before you try again.")
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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

    fn append(&mut self, id: &Id, at: u64, got: Option<Got>) {
        let line = Line { phone: id.0.clone(), key: id.1.clone(), at, got };
        if let Some(file) = &mut self.file
            && let Ok(mut json) = serde_json::to_vec(&line)
        {
            json.push(b'\n');
            if let Err(error) = file.write_all(&json) {
                tracing::warn!("couldn't write {}: {error}", self.path.display());
            }
            self.lines += 1;
        }
        if self.lines > 3 * KEEP {
            self.rewrite();
        }
    }

    /// Writes only what is still kept, and goes on appending to that.
    fn rewrite(&mut self) {
        let written = self.write_new(&self.path.with_extension("new"));
        match written {
            Ok((file, lines)) => (self.file, self.lines) = (Some(file), lines),
            Err(error) => tracing::warn!("couldn't write {}: {error}", self.path.display()),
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
