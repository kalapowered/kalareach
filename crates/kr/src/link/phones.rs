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
use kr_net::{CLOCKS, NewPhone, plain_name};
use kr_wire::push::PushPass;
use kr_wire::{Hello, Phone, Removal, closed};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// Signed removals that are kept, to tell phones.
const MOST_REMOVALS: usize = 100;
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
    /// Let in on a phone's grant, not by a person at this computer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    granted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push: Option<PushPass>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Saved {
    phones: Vec<Entry>,
    /// Keys that were removed. None gets in on a grant; a code or digits compared here takes one
    /// off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<String>,
    /// The signed removals that were acted on, newest last, to tell phones and to act on each once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removals: Vec<Removal>,
}

struct Open {
    pairing: String,
    connection: Connection,
    /// It has a control stream, so the app is there.
    control: bool,
}

#[derive(Default)]
struct State {
    saved: Saved,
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
        let saved = match std::fs::read(&file) {
            Ok(json) => match serde_json::from_slice::<Saved>(&json) {
                Ok(saved) => saved,
                Err(error) => {
                    // Kept for whoever wants to look, and not written over.
                    tracing::error!("{} is damaged: {error}", file.display());
                    let _ = std::fs::rename(&file, file.with_extension("damaged"));
                    Saved::default()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(error) => {
                return Err(error).with_context(|| format!("can't read {}", file.display()));
            }
        };
        Ok(Phones { state: Mutex::new(State { saved, ..State::default() }), file })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self, saved: &Saved) -> io::Result<()> {
        let new = self.file.with_extension("new");
        let written = (|| {
            let mut file = File::create(&new)?;
            system::make_private(&new)?;
            file.write_all(&serde_json::to_vec_pretty(saved)?)?;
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
    /// older one's connections. Nothing changes if it can't be written. A phone that was removed
    /// is let in again this way only, on purpose at this computer.
    pub fn add(&self, phone: &NewPhone) -> io::Result<Vec<Connection>> {
        let mut state = self.state();
        let key = phone.key.to_string();
        let mut saved = state.saved.clone();
        saved.removed.retain(|removed| *removed != key);
        saved.phones.retain(|entry| entry.key != key);
        saved.phones.push(entry(phone));
        self.write(&saved)?;
        let old: Vec<String> = state
            .saved
            .phones
            .iter()
            .filter(|entry| entry.key == key)
            .map(|entry| entry.pairing.clone())
            .collect();
        state.saved = saved;
        Ok(state
            .open
            .values()
            .filter(|open| old.contains(&open.pairing))
            .map(|open| open.connection.clone())
            .collect())
    }

    /// Puts a phone with a grant on the list, unless it was removed. Returns its pairing id and
    /// whether it is new: a phone that is on the list already keeps the id it has.
    pub fn add_granted(&self, phone: &NewPhone) -> io::Result<Option<(String, bool)>> {
        let mut state = self.state();
        let key = phone.key.to_string();
        if state.saved.removed.contains(&key) {
            return Ok(None);
        }
        if let Some(known) = state.saved.phones.iter().find(|entry| entry.key == key) {
            return Ok(Some((known.pairing.clone(), false)));
        }
        let mut saved = state.saved.clone();
        saved.phones.push(Entry { granted: true, ..entry(phone) });
        self.write(&saved)?;
        state.saved = saved;
        Ok(Some((phone.pairing.clone(), true)))
    }

    /// The pairing id of the phone with this key, if it may get in.
    pub fn pairing_of(&self, key: &str) -> Option<String> {
        let state = self.state();
        state.saved.phones.iter().find(|entry| entry.key == key).map(|entry| entry.pairing.clone())
    }

    /// Acts on a signed removal, which the caller has checked, and returns the connections to
    /// close. One that was acted on before, or that is older than a pairing that a person made here
    /// with its key, does nothing. A grant doesn't outrank a removal: it may have come late.
    pub fn apply(&self, removal: &Removal) -> io::Result<Vec<Connection>> {
        let mut state = self.state();
        // Each phone that passes a removal on signs it again, so the signer doesn't tell two apart.
        let done = state.saved.removals.iter().any(|done| {
            done.account == removal.account
                && done.removed == removal.removed
                && done.made == removal.made
        });
        let newer = state.saved.phones.iter().any(|entry| {
            entry.key == removal.removed && !entry.granted && removal.made + CLOCKS < entry.paired
        });
        if done || newer {
            return Ok(Vec::new());
        }
        let mut saved = state.saved.clone();
        let gone: Vec<String> = saved
            .phones
            .iter()
            .filter(|entry| entry.key == removal.removed)
            .map(|entry| entry.pairing.clone())
            .collect();
        saved.phones.retain(|entry| entry.key != removal.removed);
        put_removed(&mut saved.removed, &removal.removed);
        saved.removals.push(removal.clone());
        if saved.removals.len() > MOST_REMOVALS {
            saved.removals.remove(0);
        }
        self.write(&saved)?;
        state.saved = saved;
        Ok(state
            .open
            .values()
            .filter(|open| gone.contains(&open.pairing))
            .map(|open| open.connection.clone())
            .collect())
    }

    /// Whether this key was removed and hasn't been let in here since.
    pub fn is_removed(&self, key: &str) -> bool {
        self.state().saved.removed.iter().any(|removed| removed == key)
    }

    /// The signed removals that were acted on.
    pub fn removals(&self) -> Vec<Removal> {
        self.state().saved.removals.clone()
    }

    /// Takes a connection in, if its key is on the list.
    pub fn join(&self, connection: &Connection) -> Option<Caller> {
        let key: EndpointId = connection.remote_id();
        let key = key.to_string();
        let mut state = self.state();
        let pairing = state.saved.phones.iter().find(|entry| entry.key == key)?.pairing.clone();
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
        self.state().saved.phones.iter().any(|entry| entry.pairing == caller.pairing)
    }

    /// The phone's app is there, and this is what it calls itself now.
    pub fn greet(&self, caller: &Caller, hello: &Hello) {
        let mut state = self.state();
        if let Some(open) = state.open.get_mut(&caller.conn) {
            open.control = true;
        }
        let entries = &mut state.saved.phones;
        let Some(entry) = entries.iter_mut().find(|entry| entry.pairing == caller.pairing) else {
            return;
        };
        let name = plain_name(&hello.name, &entry.name);
        let system = plain_name(&hello.system, &entry.system);
        if name != entry.name || system != entry.system {
            entry.name = name;
            entry.system = system;
            self.write_or_log(&state.saved);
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
        let Some(entry) = state.saved.phones.iter_mut().find(|entry| entry.pairing == pairing)
        else {
            return;
        };
        let write = entry.seen.is_none_or(|seen| now.saturating_sub(seen) >= SEEN_AGAIN);
        entry.seen = Some(now);
        if write {
            self.write_or_log(&state.saved);
        }
    }

    /// Takes a phone off the list and returns its connections, which the caller closes.
    pub fn remove(&self, pairing: &str) -> Option<(Phone, Vec<Connection>)> {
        let mut state = self.state();
        let at = state.saved.phones.iter().position(|entry| entry.pairing == pairing)?;
        let entry = state.saved.phones.remove(at);
        put_removed(&mut state.saved.removed, &entry.key);
        let written = self.write(&state.saved).or_else(|error| {
            tracing::error!("couldn't write {}: {error}", self.file.display());
            // A phone that is back after a restart is worse than a list to make again. The old
            // file goes, which also makes room for the new one.
            match std::fs::remove_file(&self.file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            if let Err(error) = self.write(&state.saved) {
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
        let Some(entry) = state.saved.phones.iter_mut().find(|entry| entry.pairing == pairing)
        else {
            return false;
        };
        entry.push = pass;
        self.write(&state.saved).is_ok()
    }

    /// Forgets this pass of a phone, unless it has given a newer one since.
    pub fn pass_gone(&self, pairing: &str, pass: &PushPass) {
        let mut state = self.state();
        let Some(entry) = state.saved.phones.iter_mut().find(|entry| entry.pairing == pairing)
        else {
            return;
        };
        if entry.push.as_ref() == Some(pass) {
            entry.push = None;
            self.write_or_log(&state.saved);
        }
    }

    fn write_or_log(&self, saved: &Saved) {
        if let Err(error) = self.write(saved) {
            tracing::warn!("couldn't write {}: {error}", self.file.display());
        }
    }

    /// The list, for somebody whose pairing is `me`.
    pub fn list(&self, me: &str) -> Vec<Phone> {
        let state = self.state();
        state
            .saved
            .phones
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
            .saved
            .phones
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
        let entry = state.saved.phones.iter().find(|entry| entry.pairing == pairing);
        entry.map(|entry| entry.name.clone()).unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.state().saved.phones.is_empty()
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

fn entry(phone: &NewPhone) -> Entry {
    Entry {
        pairing: phone.pairing.clone(),
        key: phone.key.to_string(),
        name: phone.name.clone(),
        system: phone.system.clone(),
        paired: now(),
        granted: false,
        seen: None,
        push: None,
    }
}

fn put_removed(removed: &mut Vec<String>, key: &str) {
    if !removed.iter().any(|one| one == key) {
        removed.push(key.to_owned());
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
