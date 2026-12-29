// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The phones that may connect, and their connections that are open now.
//!
//! One lock holds both, so a phone that is being removed can't slip back in: either its new
//! connection is here when it is removed and gets closed, or it is refused.

use super::Pushable;
use crate::hub::now;
use crate::system;
use anyhow::Context;
use kr_net::iroh::EndpointId;
use kr_net::iroh::endpoint::Connection;
use kr_net::{NewPhone, plain_name};
use kr_wire::push::PushPass;
use kr_wire::{Hello, Phone, closed};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// How often a connection may rewrite the file only to note when a phone was last seen.
const SEEN_AGAIN: u64 = 60_000;

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    pairing: String,
    key: String,
    name: String,
    #[serde(default)]
    system: String,
    paired: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push: Option<PushPass>,
}

#[derive(Default, Serialize, Deserialize)]
struct Saved {
    phones: Vec<Entry>,
}

struct Open {
    pairing: String,
    connection: Connection,
    /// It has a control stream, so the app is there.
    control: bool,
}

#[derive(Default)]
struct State {
    list: Vec<Entry>,
    open: HashMap<u64, Open>,
    last: u64,
}

pub struct Phones {
    state: Mutex<State>,
    file: PathBuf,
}

/// A connection of a phone on the list.
#[derive(Clone)]
pub struct Caller {
    pub conn: u64,
    pub pairing: String,
    /// The phone's key, which stays the same when it pairs again.
    pub key: String,
}

impl Phones {
    /// Fails if a list is there but can't be read: an empty one in its place would be written over
    /// it at the next pairing.
    pub fn load(file: PathBuf) -> anyhow::Result<Phones> {
        let list = match std::fs::read(&file) {
            Ok(json) => match serde_json::from_slice::<Saved>(&json) {
                Ok(saved) => saved.phones,
                Err(error) => {
                    // Kept for whoever wants to look, and not written over.
                    tracing::error!("{} is damaged: {error}", file.display());
                    let _ = std::fs::rename(&file, file.with_extension("damaged"));
                    Vec::new()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(error).with_context(|| format!("can't read {}", file.display()));
            }
        };
        Ok(Phones { state: Mutex::new(State { list, ..State::default() }), file })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self, list: &[Entry]) -> io::Result<()> {
        let saved = Saved { phones: list.to_vec() };
        let new = self.file.with_extension("new");
        let written = (|| {
            let mut file = File::create(&new)?;
            system::make_private(&new)?;
            file.write_all(&serde_json::to_vec_pretty(&saved)?)?;
            file.sync_all()?;
            system::replace(&new, &self.file)
        })();
        if written.is_err() {
            // It would take room that the next try needs.
            let _ = std::fs::remove_file(&new);
        }
        written
    }

    /// Puts a new pairing on the list in place of an older one of the same phone, and returns the
    /// older one's connections. Nothing changes if it can't be written.
    pub fn add(&self, phone: &NewPhone) -> io::Result<Vec<Connection>> {
        let mut state = self.state();
        let key = phone.key.to_string();
        let mut list = state.list.clone();
        list.retain(|entry| entry.key != key);
        list.push(Entry {
            pairing: phone.pairing.clone(),
            key: key.clone(),
            name: phone.name.clone(),
            system: phone.system.clone(),
            paired: now(),
            seen: None,
            push: None,
        });
        self.write(&list)?;
        let old: Vec<String> = state
            .list
            .iter()
            .filter(|entry| entry.key == key)
            .map(|entry| entry.pairing.clone())
            .collect();
        state.list = list;
        Ok(state
            .open
            .values()
            .filter(|open| old.contains(&open.pairing))
            .map(|open| open.connection.clone())
            .collect())
    }

    /// Takes a connection in, if its key is on the list.
    pub fn join(&self, connection: &Connection) -> Option<Caller> {
        let key: EndpointId = connection.remote_id();
        let key = key.to_string();
        let mut state = self.state();
        let pairing = state.list.iter().find(|entry| entry.key == key)?.pairing.clone();
        state.last += 1;
        let conn = state.last;
        let open =
            Open { pairing: pairing.clone(), connection: connection.clone(), control: false };
        state.open.insert(conn, open);
        self.saw(&mut state, &pairing);
        Some(Caller { conn, pairing, key })
    }

    /// Whether this connection's pairing is still on the list.
    pub fn allows(&self, caller: &Caller) -> bool {
        self.state().list.iter().any(|entry| entry.pairing == caller.pairing)
    }

    /// The phone's app is there, and this is what it calls itself now.
    pub fn greet(&self, caller: &Caller, hello: &Hello) {
        let mut state = self.state();
        if let Some(open) = state.open.get_mut(&caller.conn) {
            open.control = true;
        }
        let Some(entry) = state.list.iter_mut().find(|entry| entry.pairing == caller.pairing)
        else {
            return;
        };
        let name = plain_name(&hello.name, &entry.name);
        let system = plain_name(&hello.system, &entry.system);
        if name != entry.name || system != entry.system {
            entry.name = name;
            entry.system = system;
            self.write_or_log(&state.list);
        }
    }

    pub fn leave(&self, conn: u64) {
        let mut state = self.state();
        if let Some(open) = state.open.remove(&conn) {
            self.saw(&mut state, &open.pairing);
        }
    }

    fn saw(&self, state: &mut State, pairing: &str) {
        let now = now();
        let Some(entry) = state.list.iter_mut().find(|entry| entry.pairing == pairing) else {
            return;
        };
        let write = entry.seen.is_none_or(|seen| now.saturating_sub(seen) >= SEEN_AGAIN);
        entry.seen = Some(now);
        if write {
            self.write_or_log(&state.list);
        }
    }

    /// Takes a phone off the list and returns its connections, which the caller closes.
    pub fn remove(&self, pairing: &str) -> Option<(Phone, Vec<Connection>)> {
        let mut state = self.state();
        let at = state.list.iter().position(|entry| entry.pairing == pairing)?;
        let entry = state.list.remove(at);
        let written = self.write(&state.list).or_else(|error| {
            tracing::error!("couldn't write {}: {error}", self.file.display());
            // A phone that is back after a restart is worse than a list to make again. The old
            // file goes, which also makes room for the new one.
            match std::fs::remove_file(&self.file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            if let Err(error) = self.write(&state.list) {
                tracing::error!("the list of phones isn't saved: {error}");
            }
            Ok::<(), io::Error>(())
        });
        let phone = phone_of(&entry, false, false);
        let connections = state
            .open
            .values()
            .filter(|open| open.pairing == pairing)
            .map(|open| open.connection.clone())
            .collect();
        if let Err(error) = written {
            // It stays out until kr starts again, and the caller says that it didn't work.
            tracing::error!("couldn't remove {}: {error}", self.file.display());
            for open in state.open.values().filter(|open| open.pairing == pairing) {
                open.connection.close(closed::NOT_PAIRED.into(), b"");
            }
            return None;
        }
        Some((phone, connections))
    }

    pub fn set_push(&self, pairing: &str, pass: Option<PushPass>) -> bool {
        // Both are short: a token of our server and 32 bytes in base64.
        if pass.as_ref().is_some_and(|pass| pass.pass.len() > 4096 || pass.key.len() > 128) {
            return false;
        }
        let mut state = self.state();
        let Some(entry) = state.list.iter_mut().find(|entry| entry.pairing == pairing) else {
            return false;
        };
        entry.push = pass;
        self.write(&state.list).is_ok()
    }

    /// Forgets this pass of a phone, unless it has given a newer one since.
    pub fn pass_gone(&self, pairing: &str, pass: &PushPass) {
        let mut state = self.state();
        let Some(entry) = state.list.iter_mut().find(|entry| entry.pairing == pairing) else {
            return;
        };
        if entry.push.as_ref() == Some(pass) {
            entry.push = None;
            self.write_or_log(&state.list);
        }
    }

    fn write_or_log(&self, list: &[Entry]) {
        if let Err(error) = self.write(list) {
            tracing::warn!("couldn't write {}: {error}", self.file.display());
        }
    }

    /// The list, for somebody whose pairing is `me`.
    pub fn list(&self, me: &str) -> Vec<Phone> {
        let state = self.state();
        state
            .list
            .iter()
            .map(|entry| {
                let here =
                    state.open.values().any(|open| open.control && open.pairing == entry.pairing);
                phone_of(entry, here, entry.pairing == me)
            })
            .collect()
    }

    pub fn pushable(&self) -> Vec<Pushable> {
        let state = self.state();
        state
            .list
            .iter()
            .filter_map(|entry| {
                Some(Pushable {
                    phone: entry.pairing.clone(),
                    name: entry.name.clone(),
                    pass: entry.push.clone()?,
                })
            })
            .collect()
    }

    pub fn name(&self, pairing: &str) -> String {
        let state = self.state();
        let entry = state.list.iter().find(|entry| entry.pairing == pairing);
        entry.map(|entry| entry.name.clone()).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.state().list.is_empty()
    }

    /// Whether a phone's connection goes straight to this computer now, not through the relay.
    pub fn any_direct(&self) -> bool {
        self.state().open.values().any(|open| {
            open.connection.paths().iter().any(|path| path.is_selected() && path.is_ip())
        })
    }

    pub fn connections(&self) -> Vec<Connection> {
        self.state().open.values().map(|open| open.connection.clone()).collect()
    }
}

fn phone_of(entry: &Entry, here: bool, this: bool) -> Phone {
    Phone {
        id: entry.pairing.clone(),
        name: entry.name.clone(),
        paired: entry.paired,
        seen: entry.seen,
        here,
        this,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_net::iroh::SecretKey;

    #[test]
    fn a_removal_that_cannot_be_written_holds_after_a_restart() {
        let folder = std::env::temp_dir().join(format!("kr-removal-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("phones.json");
        let phones = Phones::load(file.clone()).unwrap();
        for name in ["kept", "removed"] {
            let phone = NewPhone {
                key: SecretKey::generate().public(),
                pairing: name.into(),
                name: name.into(),
                system: String::new(),
            };
            phones.add(&phone).unwrap();
        }
        // No new list can be written, as on a full disk.
        std::fs::create_dir(file.with_extension("new")).unwrap();

        assert!(phones.remove("removed").is_some());

        let after = Phones::load(file.clone()).unwrap().list("");
        assert!(after.iter().all(|phone| phone.id != "removed"), "it is back");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
