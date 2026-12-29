// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! This computer's sign-in, and what it takes from our server while signed in: the removals that
//! phones signed. Nobody gets in on what the server says; `docs/accounts.md` has the rules.

use super::{Link, phones};
use crate::hub::now;
use crate::system;
use kr_net::iroh::EndpointId;
use kr_net::{AccountError, Accounts, CLOCKS, SignedIn, grant_is_signed, removal_is_signed};
use kr_wire::{Removal, closed};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};

/// How often a computer that listens asks for removals.
const AGAIN: Duration = Duration::from_secs(5 * 60);
/// How long the connection may take to be there for a request of a person who waits.
const CONNECTING: Duration = Duration::from_secs(10);

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    signed: SignedIn,
    /// When this computer signed in. A removal of it from before is about an earlier time.
    since: u64,
}

pub struct Account {
    kept: Mutex<Option<Kept>>,
    file: PathBuf,
    /// Requests of the person at this computer that are under way.
    busy: AtomicUsize,
    changed: Notify,
}

impl Account {
    pub fn load(file: PathBuf) -> Account {
        let kept = match std::fs::read(&file) {
            Ok(json) => serde_json::from_slice(&json)
                .inspect_err(|error| tracing::error!("{} is damaged: {error}", file.display()))
                .ok(),
            Err(_) => None,
        };
        Account { kept: Mutex::new(kept), file, busy: AtomicUsize::new(0), changed: Notify::new() }
    }

    fn kept(&self) -> MutexGuard<'_, Option<Kept>> {
        self.kept.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn signed(&self) -> Option<SignedIn> {
        self.kept().as_ref().map(|kept| kept.signed.clone())
    }

    /// Whether a request of a person needs the connection now.
    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed) > 0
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
        server.send_code(&self.inner.key, email).await
    }

    pub async fn sign_in(&self, email: &str, code: &str) -> Result<(), AccountError> {
        let (server, _busy) = self.server().await?;
        let name = self.inner.hub.machine().name;
        let name = kr_net::plain_name(&name, "Computer");
        let mut signed = server.sign_in(&self.inner.key, email, code, "machine", &name).await?;
        // The address as the person typed it, which is what gets printed: not what the server says.
        signed.email = email.to_lowercase();
        let kept = Kept { signed, since: now() };
        self.inner.account.set(Some(kept)).map_err(|error| {
            tracing::error!("couldn't keep the sign-in: {error}");
            AccountError::Refused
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

    /// Asks our server for the removals and acts on them.
    pub async fn refresh(&self) -> Result<(), AccountError> {
        let Some(signed) = self.inner.account.signed() else { return Err(AccountError::SignedOut) };
        let (server, _busy) = self.server().await?;
        let name = kr_net::plain_name(&self.inner.hub.machine().name, "Computer");
        match server.list(&self.inner.key, &signed, &name).await {
            Ok(listing) => {
                let mut removals = listing.removals;
                removals.sort_by_key(|removal| removal.made);
                for removal in &removals {
                    self.removed_by(removal);
                }
                Ok(())
            }
            Err(AccountError::SignedOut) => {
                tracing::info!("this computer was taken off the account");
                if let Err(error) = self.inner.account.set(None) {
                    tracing::warn!("couldn't sign out: {error}");
                }
                Err(AccountError::SignedOut)
            }
            Err(error) => Err(error),
        }
    }

    /// Acts on a removal if a phone that may get in signed it. Returns whether it is one of those.
    /// Such a phone may take any other off anyway, so it needs no account here.
    pub fn removed_by(&self, removal: &Removal) -> bool {
        let me = self.inner.key.public().to_string();
        if !removal_is_signed(removal) || !may_remove(&self.inner.phones, removal, &me) {
            return false;
        }
        if removal.removed == me {
            // Only the account that this computer is signed in to can sign it out.
            let ours = self.inner.account.kept().as_ref().is_some_and(|kept| {
                kept.signed.account == removal.account && removal.made + CLOCKS >= kept.since
            });
            if ours && let Err(error) = self.inner.account.set(None) {
                tracing::warn!("couldn't sign out: {error}");
            }
            return true;
        }
        match self.inner.phones.apply(removal) {
            Ok(connections) => {
                for connection in connections {
                    connection.close(closed::NOT_PAIRED.into(), b"");
                }
                true
            }
            Err(error) => {
                tracing::error!("couldn't take a phone off the list: {error}");
                false
            }
        }
    }
}

/// A phone that may get in may take a device off, and so may one that such a phone signed for. The
/// grant's age doesn't matter: a removal only takes away.
fn may_remove(phones: &phones::Phones, removal: &Removal, me: &str) -> bool {
    if phones.pairing_of(&removal.signer).is_some() {
        return true;
    }
    removal.grant.as_ref().is_some_and(|grant| {
        grant.account == removal.account
            && grant.computer == me
            && grant.phone == removal.signer
            && removal.signer.parse::<EndpointId>().is_ok()
            && grant_is_signed(grant)
            && phones.pairing_of(&grant.signer).as_deref() == Some(grant.pairing.as_str())
    })
}

/// Asks for removals every few minutes while this computer is signed in and listens.
pub async fn keep_fresh(link: Link) {
    loop {
        let changed = link.inner.account.changed.notified();
        if link.inner.account.signed().is_some() {
            // There is one only while somebody can get in or is being let in, and until then there
            // is nothing that a removal could take away.
            if link.inner.net.endpoint().await.is_some()
                && let Err(error) = link.refresh().await
            {
                tracing::debug!("no removals: {error}");
            }
            tokio::select! {
                () = sleep(AGAIN) => {}
                () = changed => {}
            }
        } else {
            changed.await;
        }
    }
}
