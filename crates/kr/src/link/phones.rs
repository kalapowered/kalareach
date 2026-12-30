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
use kr_net::{CLOCKS, CanGetIn, NewPhone, plain_name, removal_is_sound};
use kr_wire::push::PushPass;
use kr_wire::{Hello, Phone, Removal, closed};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Seek, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use tokio::sync::{broadcast, watch};

/// The list's file is filled up with blanks by at least this much, so that a removal can be
/// written over it where it lies when the disk is full.
const SPARE: usize = 16 * 1024;
/// Signed removals that are kept, to tell phones.
const MOST_REMOVALS: usize = 100;
/// The most keys that are barred before the account can add none that this computer never let in:
/// whoever can make removals up could fill the file without end.
const MOST_BARRED: usize = 1000;
/// How long kr goes on listening for a removed phone that hasn't heard of it.
const TELL_FOR: u64 = 7 * 24 * 60 * 60_000;
/// How long `kr status` says that the account removed a phone.
const LATELY: u64 = 7 * 24 * 60 * 60_000;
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
    /// What its app spoke when it was last here. Nothing for an app that hasn't been since this
    /// was kept.
    #[serde(default)]
    wire: u32,
    /// Wants no notification when an agent has finished.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    quiet: bool,
    /// What a newer version keeps here, so that going back to this one doesn't drop it.
    #[serde(flatten)]
    later: serde_json::Map<String, serde_json::Value>,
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
    /// Keys that were removed here, by a person or by the account, also once let in again. A
    /// phone that left by itself isn't one. Nothing only in a list from before this was kept.
    #[serde(default)]
    taken: Option<Vec<String>>,
    /// The phones that the account removed from this computer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    left: Vec<Left>,
    /// Removed phones that haven't heard of it: the key, and when it was removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    untold: Vec<(String, u64)>,
    #[serde(flatten)]
    later: serde_json::Map<String, serde_json::Value>,
}

/// A phone that the account removed from this computer, and when.
#[derive(Clone, Serialize, Deserialize)]
pub struct Left {
    key: String,
    pub name: String,
    pub at: u64,
}

impl Left {
    pub fn is(&self, key: &str) -> bool {
        self.key == key
    }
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
    /// Who can get in, which a computer that is signed in tells the account.
    listed: watch::Sender<Vec<CanGetIn>>,
    /// A phone was taken off and the disk didn't take it. Changed with `state` held.
    unsaved: AtomicBool,
    /// The keys of phones, as they are taken off the list.
    gone: broadcast::Sender<String>,
}

/// What a removal took off the list.
#[derive(Default)]
pub struct Cut {
    /// To close, whether or not the list could be saved.
    pub connections: Vec<Connection>,
    pub names: Vec<String>,
    /// Why the phone would be back after a restart.
    pub failed: Option<io::Error>,
    /// The phone that a removal brought by a phone names is still on the list.
    pub kept: bool,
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
        // A list from before: whatever was barred then counts as removed. Goes once no computer
        // has such a list.
        let mut saved = saved;
        saved.taken.get_or_insert_with(|| saved.removed.clone());
        // One that a list from before took in at any size would still shut every phone out.
        saved.removals.retain(removal_is_sound);
        let listed = watch::Sender::new(can_get_in(&saved));
        let state = Mutex::new(State { saved, ..State::default() });
        let gone = broadcast::channel(MOST_REMOVALS).0;
        Ok(Phones { state, file, listed, unsaved: AtomicBool::new(false), gone })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self, saved: &Saved) -> io::Result<()> {
        let new = self.file.with_extension("new");
        let written = (|| {
            let mut file = File::create(&new)?;
            system::make_private(&new)?;
            let mut json = serde_json::to_vec_pretty(saved)?;
            json.resize((json.len() + SPARE).next_multiple_of(4096), b' ');
            file.write_all(&json)?;
            file.sync_all()?;
            system::replace(&new, &self.file)
        })();
        match &written {
            Ok(()) => self.is_saved(saved),
            // It would take room that the next try needs.
            Err(_) => drop(std::fs::remove_file(&new)),
        }
        written
    }

    fn is_saved(&self, saved: &Saved) {
        self.unsaved.store(false, Ordering::Relaxed);
        self.list_is(saved);
    }

    /// Only once the disk has it: the account hears of it, and a restart must not bring back a
    /// phone that was said to be out.
    fn list_is(&self, saved: &Saved) {
        let listed = can_get_in(saved);
        self.listed.send_if_modified(|before| {
            let other = *before != listed;
            *before = listed;
            other
        });
    }

    /// Writes over the list where it lies. A full disk takes no new file, but it does take other
    /// words in the room that a file has.
    fn write_over(&self, saved: &Saved) -> io::Result<()> {
        let mut file = File::options().write(true).open(&self.file)?;
        let mut json = serde_json::to_vec_pretty(saved)?;
        let room = usize::try_from(file.metadata()?.len()).unwrap_or(0);
        if json.len() > room {
            return Err(io::ErrorKind::StorageFull.into());
        }
        json.resize(room, b' ');
        // Nothing reads it as a list until all of it is there, also when the power goes: half
        // old and half new could read as a list that nobody wrote.
        file.write_all(b"\0")?;
        file.sync_all()?;
        file.write_all(&json[1..])?;
        file.sync_all()?;
        file.rewind()?;
        file.write_all(&json[..1])?;
        file.sync_all()?;
        self.is_saved(saved);
        Ok(())
    }

    /// Writes a list that a phone was taken off, which holds from now on either way. A phone that
    /// is back after a restart is worse than a list to make again, so the old file goes if neither
    /// a new one nor the old one takes the list.
    fn write_without(&self, saved: &Saved) -> io::Result<()> {
        self.write(saved).or_else(|error| {
            tracing::error!("couldn't write {}: {error}", self.file.display());
            if self.write_over(saved).is_ok() {
                return Ok(());
            }
            match std::fs::remove_file(&self.file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    // The same list, but whoever waits for another has to try again soon.
                    if !self.unsaved.swap(true, Ordering::Relaxed) {
                        self.listed.send_modify(|_| {});
                    }
                    return Err(error);
                }
                _ => self.list_is(saved),
            }
            if let Err(error) = self.write(saved) {
                tracing::error!("the list of phones isn't saved: {error}");
                self.unsaved.store(true, Ordering::Relaxed);
            }
            Ok(())
        })
    }

    /// Whether a phone was taken off and the list on the disk doesn't say so yet.
    pub fn unsaved(&self) -> bool {
        self.unsaved.load(Ordering::Relaxed)
    }

    /// Tries again to save a list that the disk didn't take, once there may be room.
    pub fn save_again(&self) {
        let state = self.state();
        if self.unsaved.load(Ordering::Relaxed) {
            self.write_or_log(&state.saved);
        }
    }

    /// Who can get in, and whenever that changes.
    pub fn watch(&self) -> watch::Receiver<Vec<CanGetIn>> {
        self.listed.subscribe()
    }

    /// Tells of every phone that is taken off the list from now on, by its key.
    pub fn gone(&self) -> broadcast::Receiver<String> {
        self.gone.subscribe()
    }

    /// Puts a new pairing on the list in place of an older one of the same phone, and returns the
    /// older one's connections. Nothing changes if it can't be written. A phone that was removed
    /// is let in again this way only, on purpose at this computer.
    pub fn add(&self, phone: &NewPhone) -> io::Result<Vec<Connection>> {
        let mut state = self.state();
        let key = phone.key.to_string();
        let mut saved = state.saved.clone();
        saved.removed.retain(|removed| *removed != key);
        saved.left.retain(|left| left.key != key);
        saved.untold.retain(|(other, _)| *other != key);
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

    /// Puts a phone with a grant on the list, unless it was removed, or the phone that signed the
    /// grant is off the list: looked at in one go, so that no removal comes between. Returns its
    /// pairing id and whether it is new: a phone that is on the list already keeps the id it has.
    pub fn add_granted(
        &self,
        phone: &NewPhone,
        signer: &str,
        theirs: &str,
    ) -> io::Result<Option<(String, bool)>> {
        let mut state = self.state();
        let key = phone.key.to_string();
        let mut phones = state.saved.phones.iter();
        let signed = phones.any(|entry| entry.key == signer && entry.pairing == theirs);
        if !signed || state.saved.removed.contains(&key) {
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

    /// Acts on a signed removal that a phone brought, which the caller has checked. Nothing if
    /// its signer no longer counts here. One that names pairings here is as one that the account
    /// lists. One that names none does nothing if it was acted on before, or if it seems older
    /// than a pairing that a person made here with its key. A grant doesn't outrank a removal: it
    /// may have come late.
    pub fn apply(&self, removal: &Removal, me: &str) -> Option<Cut> {
        let mut state = self.state();
        if !signer_counts(&state.saved, removal, me) {
            return None;
        }
        let doors = removal.at.iter().flatten().filter(|door| door.computer == me);
        let here: Vec<&str> = doors.map(|door| door.pairing.as_str()).collect();
        let mine = |entry: &Entry| entry.key == removal.removed;
        let mut cut = if !here.is_empty() {
            self.cut_from(&mut state, removal, &here)
        // Each phone that passes a removal on signs it again, so the signer doesn't tell two apart.
        } else if state.saved.removals.iter().any(|done| same(done, removal)) {
            self.again(&state)
        } else if state.saved.phones.iter().any(|entry| mine(entry) && since(entry, removal)) {
            Cut::default()
        } else {
            self.take_for(&mut state, removal, mine)
        };
        cut.kept = state.saved.phones.iter().any(mine);
        Some(cut)
    }

    /// Nothing more to take off, unless the disk didn't take what was done then.
    fn again(&self, state: &State) -> Cut {
        let unsaved = self.unsaved.load(Ordering::Relaxed);
        let failed = unsaved.then(|| self.write_without(&state.saved).err()).flatten();
        Cut { failed, ..Cut::default() }
    }

    /// Acts on a removal that the account lists and that names pairings. Of this computer's, the
    /// one that it names goes, and one from a grant; one that a person made here since, which it
    /// can't have named, stays. A key that isn't on the list gets in on no grant from now on. No
    /// clock is asked.
    pub fn cut(&self, removal: &Removal, me: &str, here: &[&str]) -> Cut {
        let mut state = self.state();
        if !signer_counts(&state.saved, removal, me) {
            return Cut::default();
        }
        self.cut_from(&mut state, removal, here)
    }

    fn cut_from(&self, state: &mut State, removal: &Removal, here: &[&str]) -> Cut {
        let goes = |entry: &Entry| {
            entry.key == removal.removed
                && (entry.granted || here.contains(&entry.pairing.as_str()))
        };
        let phones = &state.saved.phones;
        let nothing = if phones.iter().any(|entry| entry.key == removal.removed) {
            !phones.iter().any(goes)
        } else {
            state.saved.removed.contains(&removal.removed)
                || state.saved.removed.len() >= MOST_BARRED
        };
        if nothing {
            return self.again(state);
        }
        self.take_for(state, removal, goes)
    }

    /// Takes off the entries that go, bars the key that the removal names, and saves.
    fn take_for(&self, state: &mut State, removal: &Removal, goes: impl Fn(&Entry) -> bool) -> Cut {
        let phones = std::mem::take(&mut state.saved.phones);
        let (gone, stay): (Vec<Entry>, Vec<Entry>) = phones.into_iter().partition(goes);
        state.saved.phones = stay;
        if !gone.is_empty() {
            let _ = self.gone.send(removal.removed.clone());
        }
        for entry in &gone {
            owe(&mut state.saved, &entry.key);
            let left = Left { key: entry.key.clone(), name: entry.name.clone(), at: now() };
            state.saved.left.retain(|other| other.key != left.key);
            state.saved.left.push(left);
        }
        put_key(&mut state.saved.removed, &removal.removed);
        put_key(state.saved.taken.get_or_insert_default(), &removal.removed);
        if !state.saved.removals.iter().any(|done| same(done, removal)) {
            state.saved.removals.push(removal.clone());
        }
        if state.saved.removals.len() > MOST_REMOVALS {
            state.saved.removals.remove(0);
        }
        let failed = self.write_without(&state.saved).err();
        let open = state.open.values();
        let open = open.filter(|open| gone.iter().any(|entry| entry.pairing == open.pairing));
        Cut {
            connections: open.map(|open| open.connection.clone()).collect(),
            names: gone.into_iter().map(|entry| entry.name).collect(),
            failed,
            kept: false,
        }
    }

    /// The phones that the account removed from here in the last week, newest last.
    pub fn left_lately(&self) -> Vec<Left> {
        let since = now().saturating_sub(LATELY);
        self.state().saved.left.iter().filter(|left| left.at >= since).cloned().collect()
    }

    /// Whether a removed phone has yet to hear of it, so that kr goes on listening for it.
    pub fn owes_word(&self) -> bool {
        let since = now().saturating_sub(TELL_FOR);
        self.state().saved.untold.iter().any(|(_, at)| *at >= since)
    }

    /// When the phone with this key was removed, if it hasn't heard of it.
    pub fn untold(&self, key: &str) -> Option<u64> {
        let state = self.state();
        state.saved.untold.iter().find(|(other, _)| other == key).map(|(_, at)| *at)
    }

    /// The phone with this key has heard that it was removed then. A later removal stays untold.
    pub fn told(&self, key: &str, removed: u64) {
        let mut state = self.state();
        let before = state.saved.untold.len();
        state.saved.untold.retain(|(other, at)| other != key || *at != removed);
        if state.saved.untold.len() < before {
            self.write_or_log(&state.saved);
        }
    }

    /// The key and name of each phone that may get in.
    pub fn names(&self) -> Vec<(String, String)> {
        let state = self.state();
        state.saved.phones.iter().map(|entry| (entry.key.clone(), entry.name.clone())).collect()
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
        if name != entry.name || system != entry.system || hello.wire != entry.wire {
            entry.name = name;
            entry.system = system;
            entry.wire = hello.wire;
            self.write_or_log(&state.saved);
        }
        self.saw(&mut state, &caller.pairing);
    }

    /// Whether every phone that was here lately can show a held message. One that hasn't been for
    /// a month says nothing about what is looked at now.
    pub fn shows_held(&self) -> bool {
        let lately = now().saturating_sub(30 * 24 * 60 * 60 * 1000);
        let state = self.state();
        let looks =
            state.saved.phones.iter().filter(|entry| entry.seen.is_some_and(|at| at > lately));
        looks.into_iter().all(|entry| entry.wire >= kr_wire::HELD)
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
        self.take_off(pairing, true)
    }

    /// The same for a phone that leaves by itself: that says nothing against what it signs later.
    pub fn leaves(&self, pairing: &str) -> Option<(Phone, Vec<Connection>)> {
        self.take_off(pairing, false)
    }

    fn take_off(&self, pairing: &str, taken: bool) -> Option<(Phone, Vec<Connection>)> {
        let mut state = self.state();
        let at = state.saved.phones.iter().position(|entry| entry.pairing == pairing)?;
        let entry = state.saved.phones.remove(at);
        put_key(&mut state.saved.removed, &entry.key);
        let _ = self.gone.send(entry.key.clone());
        if taken {
            put_key(state.saved.taken.get_or_insert_default(), &entry.key);
            owe(&mut state.saved, &entry.key);
        }
        let written = self.write_without(&state.saved);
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

    pub fn set_push(&self, pairing: &str, pass: Option<PushPass>, finished: bool) -> bool {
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
        entry.quiet = !finished;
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
                    finished: !entry.quiet,
                    card: entry.system.starts_with("iOS") || entry.system.starts_with("iPadOS"),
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
        wire: 0,
        quiet: false,
        later: Default::default(),
    }
}

/// Whether a person let this phone in here after the removal was made.
fn since(entry: &Entry, removal: &Removal) -> bool {
    !entry.granted && removal.made + CLOCKS < entry.paired
}

/// Whether whoever signed a removal may still remove a phone here: one that was lost, or that
/// signs in again by mail, must not lock the others out. Asked under the lock that the change is
/// made in, so that no removal of the signer comes between.
fn signer_counts(saved: &Saved, removal: &Removal, me: &str) -> bool {
    // A key that was removed here has no say, but for what it signs after a person let it in
    // again. Where its clock is behind, it is told that the other phone stays.
    let out = |key: &str| {
        let back = |e: &Entry| e.key == key && !e.granted && e.paired < removal.made;
        saved.taken.iter().flatten().any(|taken| taken == key) && !saved.phones.iter().any(back)
    };
    // A phone that passes one on signs it again: whoever signed it before must not be out either.
    if removal.earlier.iter().any(|key| out(key)) {
        return false;
    }
    match removal.by.iter().flatten().find(|door| door.computer == me) {
        // It was made with a pairing here, and counts only while that pairing is in.
        Some(door) => {
            let mut phones = saved.phones.iter();
            phones.any(|entry| entry.key == removal.signer && entry.pairing == door.pairing)
        }
        // It names none: not from a key that was removed here once.
        None => !out(&removal.signer),
    }
}

/// Whether two are the same removal, whoever passed it on.
fn same(one: &Removal, other: &Removal) -> bool {
    one.account == other.account && one.removed == other.removed && one.made == other.made
}

/// Notes that a removed phone is to hear of it, and drops those that have waited too long.
fn owe(saved: &mut Saved, key: &str) {
    let since = now().saturating_sub(TELL_FOR);
    saved.untold.retain(|(other, at)| other != key && *at >= since);
    saved.untold.push((key.to_owned(), now()));
}

fn can_get_in(saved: &Saved) -> Vec<CanGetIn> {
    // The account takes no more than this from one computer, so the newest go.
    let older = saved.phones.len().saturating_sub(100);
    let listed = saved.phones.iter().skip(older).map(|entry| CanGetIn {
        phone: entry.key.clone(),
        name: entry.name.clone(),
        pairing: entry.pairing.clone(),
    });
    listed.collect()
}

fn put_key(keys: &mut Vec<String>, key: &str) {
    if !keys.iter().any(|one| one == key) {
        keys.push(key.to_owned());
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

    fn new_phone(name: &str) -> NewPhone {
        NewPhone {
            key: SecretKey::generate().public(),
            pairing: name.into(),
            name: name.into(),
            system: String::new(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_removal_that_the_disk_would_not_take_is_written_once_it_does() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("kr-unsaved-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("phones.json");
        let phones = Phones::load(file.clone()).unwrap();
        phones.add(&new_phone("removed")).unwrap();
        let other = new_phone("other");
        phones.add(&other).unwrap();
        let removed = other.key.to_string();
        let (account, signer, sig) = (String::new(), String::new(), String::new());
        let removal = Removal {
            account,
            removed,
            made: now(),
            signer,
            sig,
            at: None,
            by: None,
            earlier: vec![],
        };
        let mode = |bits| {
            let permissions = std::fs::Permissions::from_mode(bits);
            std::fs::set_permissions(&folder, permissions).unwrap();
        };
        // No file there can be written or deleted.
        let only_read = std::fs::Permissions::from_mode(0o400);
        std::fs::set_permissions(&file, only_read).unwrap();
        mode(0o500);
        assert!(phones.remove("removed").is_none());
        assert!(phones.apply(&removal, "me").unwrap().failed.is_some());
        assert!(phones.apply(&removal, "me").unwrap().failed.is_some(), "asked again");
        assert_eq!(phones.watch().borrow().len(), 2, "said to be out, and back after a restart");
        mode(0o700);
        phones.save_again();
        assert!(phones.watch().borrow().is_empty());
        assert!(Phones::load(file).unwrap().list("").is_empty(), "it is back");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_removal_that_cannot_be_written_holds_after_a_restart() {
        let folder = std::env::temp_dir().join(format!("kr-removal-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("phones.json");
        let phones = Phones::load(file.clone()).unwrap();
        for name in ["kept", "removed"] {
            phones.add(&new_phone(name)).unwrap();
        }
        // No new list can be written, as on a full disk.
        std::fs::create_dir(file.with_extension("new")).unwrap();

        assert!(phones.remove("removed").is_some());

        let after = Phones::load(file.clone()).unwrap().list("");
        let ids: Vec<String> = after.into_iter().map(|phone| phone.id).collect();
        assert_eq!(ids, ["kept"], "after a restart");
        let _ = std::fs::remove_dir_all(&folder);
    }
}
