// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! This computer's sign-in. While signed in it tells the account who can get in here, and takes
//! the removals that the account lists. A removal only closes a door, so it holds whoever on the
//! account made it. Nobody gets in on what the server says; `docs/accounts.md` has the rules.

use super::phones::Cut;
use super::{Link, Tell};
use crate::system;
use kr_net::iroh::EndpointId;
use kr_net::{AccountError, Accounts, Answer, SignedIn, removal_is_signed};
use kr_wire::{Removal, Why};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, sleep_until, timeout};

/// How often a computer that listens asks for removals.
const AGAIN: Duration = Duration::from_secs(5 * 60);
/// How long `kr pair` waits to hear what a new phone removed.
const LOOKING: Duration = Duration::from_secs(5);
/// So many looks in a minute go at once, and further ones this far apart. A phone that connects or
/// asks without end must not use up what our server gives this address.
const BURST: usize = 10;
const APART: Duration = Duration::from_secs(5);
/// A phone that connects gets in after this long at the latest, with our server or without.
const AT_THE_DOOR: Duration = Duration::from_millis(1500);
/// The first try again after a look that failed; then ever later.
const RETRY: Duration = Duration::from_secs(5);
/// How long the connection may take to be there for a request of a person who waits.
const CONNECTING: Duration = Duration::from_secs(10);
/// The most that one removal that the account lists may be, as it is kept. One names a pairing or
/// two on each computer of its account, which is far less.
const LARGEST_REMOVAL: usize = 16 * 1024;
/// How long a mailed code is waited for.
const CODE: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    signed: SignedIn,
}

pub struct Account {
    kept: Mutex<Option<Kept>>,
    file: PathBuf,
    /// Requests of the person at this computer that are under way.
    busy: AtomicUsize,
    /// When a code was mailed that the person hasn't typed yet.
    mailed: Mutex<Option<Instant>>,
    changed: Notify,
    /// One look at a time.
    looks: tokio::sync::Mutex<Looks>,
}

/// When the last looks started, whether they worked or not, and the last one that did.
#[derive(Default)]
struct Looks {
    tried: VecDeque<Instant>,
    worked: Option<Instant>,
}

impl Account {
    pub fn load(file: PathBuf) -> Account {
        let kept = match std::fs::read(&file) {
            Ok(json) => serde_json::from_slice(&json)
                .inspect_err(|error| tracing::error!("{} is damaged: {error}", file.display()))
                .ok(),
            Err(_) => None,
        };
        Account {
            kept: Mutex::new(kept),
            file,
            busy: AtomicUsize::new(0),
            mailed: Mutex::new(None),
            changed: Notify::new(),
            looks: tokio::sync::Mutex::default(),
        }
    }

    fn kept(&self) -> MutexGuard<'_, Option<Kept>> {
        self.kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn signed(&self) -> Option<SignedIn> {
        self.kept().as_ref().map(|kept| kept.signed.clone())
    }

    /// Has the account looked at now, as after the computer slept.
    pub fn look_soon(&self) {
        self.changed.notify_waiters();
    }

    /// Whether a request of a person needs the connection now.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed) > 0
    }

    fn mailed(&self) -> MutexGuard<'_, Option<Instant>> {
        self.mailed.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether the person is about to type a code that was mailed to them.
    pub fn awaits_code(&self) -> bool {
        self.mailed().is_some_and(|mailed| mailed.elapsed() < CODE)
    }

    fn set(&self, new: Option<Kept>) -> io::Result<()> {
        let mut kept = self.kept();
        match &new {
            Some(new) => {
                let beside = self.file.with_extension("new");
                let mut file = File::create(&beside)?;
                system::make_private(&beside)?;
                file.write_all(&serde_json::to_vec_pretty(new)?)?;
                file.sync_all()?;
                system::replace(&beside, &self.file)?;
            }
            None => match std::fs::remove_file(&self.file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            },
        }
        *kept = new;
        drop(kept);
        self.changed.notify_waiters();
        Ok(())
    }
}

/// Counts a request under way, so that the connection is there for it.
struct Busy<'a>(&'a AtomicUsize);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Link {
    async fn server(&self) -> Result<(Accounts, Busy<'_>), AccountError> {
        let account = &self.inner.account;
        account.busy.fetch_add(1, Ordering::Relaxed);
        let busy = Busy(&account.busy);
        self.inner.net.wake();
        let endpoint = timeout(CONNECTING, self.inner.net.endpoint()).await;
        let endpoint = endpoint.ok().flatten().ok_or(AccountError::Unreachable)?;
        Ok((Accounts::new(&endpoint), busy))
    }

    /// The address that this computer is signed in with.
    pub fn signed_in(&self) -> Option<String> {
        self.inner.account.signed().map(|signed| signed.email)
    }

    pub async fn send_code(&self, email: &str) -> Result<(), AccountError> {
        let (server, _busy) = self.server().await?;
        server.send_code(&self.inner.key, email).await?;
        *self.inner.account.mailed() = Some(Instant::now());
        Ok(())
    }

    /// `alone` signs every other device out of the account: see `Accounts::sign_in`.
    pub async fn sign_in(&self, email: &str, code: &str, alone: bool) -> Result<(), AccountError> {
        let (server, _busy) = self.server().await?;
        let name = self.inner.hub.machine().name;
        let name = kr_net::plain_name(&name, "Computer");
        let key = &self.inner.key;
        let mut signed = server.sign_in(key, email, code, "machine", &name, alone).await?;
        // The address as the person typed it, which is what gets printed: not what the server says.
        signed.email = email.to_lowercase();
        *self.inner.account.mailed() = None;
        let kept = Kept { signed };
        self.inner.account.set(Some(kept)).map_err(|error| {
            tracing::error!("couldn't keep the sign-in: {error}");
            AccountError::NotSaved
        })
    }

    /// Signs out here, and tells our server if it can. Returns whether it could.
    pub async fn sign_out(&self) -> io::Result<bool> {
        let Some(signed) = self.inner.account.signed() else { return Ok(true) };
        let told = match self.server().await {
            Ok((server, _busy)) => matches!(
                server.leave(&self.inner.key, &signed).await,
                Ok(()) | Err(AccountError::SignedOut)
            ),
            Err(_) => false,
        };
        self.inner.account.set(None)?;
        Ok(told)
    }

    /// Tells the account who can get in here, and acts on the removals that it lists.
    pub async fn refresh(&self) -> Result<(), AccountError> {
        let Some(signed) = self.inner.account.signed() else { return Err(AccountError::SignedOut) };
        let (server, _busy) = self.server().await?;
        let name = kr_net::plain_name(&self.inner.hub.machine().name, "Computer");
        let list = self.inner.phones.watch();
        let mut phones = list.borrow().clone();
        loop {
            // Nothing is done with an answer to a sign-in that is over.
            let answer = server.report(&self.inner.key, &signed, &name, &phones).await;
            if self.inner.account.signed().is_none_or(|now| now.token != signed.token) {
                return Err(AccountError::SignedOut);
            }
            match answer {
                Ok(Answer::On(listing)) if listing.account == signed.account => {
                    self.obey(&signed.account, listing.removals);
                }
                Ok(Answer::On(_)) => return Ok(()),
                Ok(Answer::TakenOff(removals)) => {
                    tracing::info!("this computer was taken off the account");
                    // What was removed there while this computer was on it still holds.
                    self.obey(&signed.account, removals);
                    if let Err(error) = self.inner.account.set(None) {
                        tracing::warn!("couldn't sign out: {error}");
                    }
                    return Err(AccountError::SignedOut);
                }
                Err(error) => return Err(error),
            }
            // Again if that took anybody off, so that the account knows it at once.
            let now = list.borrow().clone();
            if now == phones {
                return Ok(());
            }
            phones = now;
        }
    }

    /// Acts on what the account lists, whoever there made it. Not on a removal by a phone that
    /// was removed from here: a lost one that signs in again by mail must not lock the others out.
    fn obey(&self, account: &str, removals: Vec<Removal>) {
        let me = self.inner.key.public().to_string();
        // In the order that they came in: the clock of whoever signed one says nothing.
        for removal in &removals {
            let counts = removal.account == account
                && removal.removed != me
                && keeps(removal)
                && removal_is_signed(removal);
            if !counts {
                continue;
            }
            match &removal.at {
                Some(doors) => {
                    let here = doors.iter().filter(|door| door.computer == me);
                    let here: Vec<&str> = here.map(|door| door.pairing.as_str()).collect();
                    // None named, and yet the phone is in: this computer hadn't said so when the
                    // removal was made. Then the times decide, so that a pairing made since stays.
                    if here.is_empty() && self.inner.phones.pairing_of(&removal.removed).is_some() {
                        if let Some(cut) = self.inner.phones.apply(removal, &me) {
                            self.close(removal, cut);
                        }
                    } else {
                        self.close(removal, self.inner.phones.cut(removal, &me, &here));
                    }
                }
                // From an app that doesn't name pairings: it counts as if its phone had brought
                // it here.
                None => {
                    let _ = self.removed_by(removal);
                }
            }
        }
    }

    /// Looks, unless a look that started since `good` has worked.
    async fn look_since(&self, good: Instant) -> Result<(), AccountError> {
        let mut looks = self.inner.account.looks.lock().await;
        if looks.worked.is_some_and(|started| started >= good) {
            return Ok(());
        }
        if looks.tried.len() == BURST
            && let (Some(first), Some(last)) = (looks.tried.front(), looks.tried.back())
            && first.elapsed() < Duration::from_secs(60)
        {
            sleep_until(*last + APART).await;
        }
        let started = Instant::now();
        looks.tried.push_back(started);
        if looks.tried.len() > BURST {
            looks.tried.pop_front();
        }
        self.refresh().await?;
        looks.worked = Some(started);
        Ok(())
    }

    /// Looks because a phone says that something was removed.
    pub(super) async fn look_now(&self) -> Result<(), AccountError> {
        self.look_since(Instant::now()).await
    }

    /// Looks before a phone that connects gets anything, without holding it up for long: with no
    /// answer from our server it gets in as it would anyway.
    pub(super) async fn look_at_the_door(&self, key: &str) {
        // Not for a stranger, who could keep us asking.
        if self.inner.account.signed().is_none() || self.inner.phones.pairing_of(key).is_none() {
            return;
        }
        let came = Instant::now();
        let link = self.clone();
        // On its own, so that a slow answer still counts when it comes.
        let look = tokio::spawn(async move { link.look_since(came).await });
        let _ = timeout(AT_THE_DOOR, look).await;
    }

    /// Looks at the account now that one more phone may get in, and returns the names of those
    /// among `before` that the account took off meanwhile.
    pub(super) async fn taken_off(&self, before: Vec<(String, String)>) -> Vec<String> {
        let _ = timeout(LOOKING, self.refresh()).await;
        let removals = self.inner.phones.removals();
        let gone = before.into_iter().filter(|(key, _)| {
            self.inner.phones.pairing_of(key).is_none()
                && removals.iter().any(|removal| &removal.removed == key)
        });
        gone.map(|(_, name)| name).collect()
    }

    /// A removal that a phone brings. Only a phone that may get in can bring one, and then it has
    /// to have signed it. Says why when it wasn't taken.
    pub fn removed_by(&self, removal: &Removal) -> Result<(), Why> {
        let may = self.inner.phones.pairing_of(&removal.signer).is_some();
        if !may || !removal_is_signed(removal) {
            return Err(Why::Other);
        }
        // One that names this computer is from before its sign-in: our server signs out a
        // computer that is taken off. One that doesn't count is taken too, so that it isn't
        // brought again.
        let me = self.inner.key.public().to_string();
        if removal.removed == me {
            return Ok(());
        }
        match self.inner.phones.apply(removal, &me) {
            Some(cut) => {
                let kept = cut.kept;
                match self.close(removal, cut) {
                    false => Err(Why::Other),
                    // Paired here since, which this removal doesn't undo.
                    true if kept => Err(Why::AddedAgain),
                    true => Ok(()),
                }
            }
            // It isn't acted on. Not so for one from an app that names no pairing while the phone
            // is still in: yes would tell the person that it is gone.
            None if removal.by.is_some() => Ok(()),
            None => match self.inner.phones.pairing_of(&removal.removed) {
                None => Ok(()),
                Some(_) => Err(Why::Other),
            },
        }
    }

    /// Closes what a removed phone has open and tells the phones that stay. Returns whether the
    /// removal is on the disk.
    fn close(&self, removal: &Removal, cut: Cut) -> bool {
        for connection in cut.connections {
            self.dismiss(connection);
        }
        for name in cut.names {
            tracing::info!("a removal took {} off the list", removal.removed);
            let _ = self.inner.tell.send(Tell::Removed { name });
        }
        if let Some(error) = &cut.failed {
            tracing::error!("couldn't keep a phone off the list: {error}");
        }
        cut.failed.is_none()
    }
}

/// Whether a removal that the account lists is one that can be kept. The kept ones are sent to
/// every phone that connects, so one of any size would shut them all out.
fn keeps(removal: &Removal) -> bool {
    removal.removed.parse::<EndpointId>().is_ok()
        && serde_json::to_vec(removal).is_ok_and(|bytes| bytes.len() <= LARGEST_REMOVAL)
}

/// Looks at the account while this computer is signed in: at the start, every few minutes, when
/// who can get in changes and after the computer slept.
pub async fn keep_fresh(link: Link) {
    let mut phones = link.inner.phones.watch();
    let mut retry = RETRY;
    loop {
        let changed = link.inner.account.changed.notified();
        link.inner.phones.save_again();
        if link.inner.account.signed().is_some() {
            // Also with no phone yet: this is how a computer hears that the account is gone.
            phones.borrow_and_update();
            let wait = match link.look_since(Instant::now()).await {
                Ok(()) => {
                    retry = RETRY;
                    AGAIN
                }
                Err(error) => {
                    tracing::debug!("no removals: {error}");
                    let wait = retry;
                    retry = (retry * 2).min(AGAIN);
                    wait
                }
            };
            tokio::select! {
                () = sleep(wait) => {}
                () = changed => {}
                // Its own look has seen what it took off.
                Ok(()) = phones.changed() => {}
            }
        } else {
            // Woken now and then all the same: a list that the disk didn't take is tried again.
            tokio::select! {
                () = changed => {}
                () = sleep(AGAIN) => {}
            }
        }
    }
}
