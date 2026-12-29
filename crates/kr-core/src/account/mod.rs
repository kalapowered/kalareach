// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Signing in on the phone. Our server says who is on the account and holds what phones signed;
//! this phone believes only digits that its person compared and signatures of phones that it
//! compared digits with. `docs/accounts.md` has the rules.

mod join;
mod sync;

pub use join::{JoinListener, JoinStep, Joining};
pub(crate) use sync::{deliver, heed, keep_fresh};

use crate::core::Core;
use crate::mailbox::{Mailbox, News};
use crate::model::now;
use crate::net::Bound;
use crate::shared::Shared;
use crate::store::{Folder, Secrets};
use crate::trouble::Trouble;
use kr_net::{AccountError, Accounts, Listed, SignedIn, plain_name};
use kr_wire::{Millis, Removal};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

const WRITTEN: &str = "account.json";

/// What the app shows of the account.
#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct AccountCard {
    /// Nothing while signed out.
    pub email: Option<String>,
    /// The other phones and computers on the account.
    pub devices: Vec<AccountDevice>,
    /// The computers that still have to hear of a removal.
    pub waiting: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct AccountDevice {
    pub id: String,
    pub name: String,
    pub computer: bool,
    /// Added here already: a computer that this phone has, or a phone that it let in.
    pub here: bool,
    /// It joined the account after this phone did. The older of two phones lets the newer one in.
    pub newer: bool,
}

#[uniffi::export(with_foreign)]
pub trait AccountListener: Send + Sync {
    fn account(&self, account: AccountCard);
}

struct AccountNews(AccountCard);

impl News for AccountNews {
    fn absorb(&mut self, next: AccountNews) -> Option<AccountNews> {
        *self = next;
        None
    }
}

/// Goes on until this is dropped.
#[derive(uniffi::Object)]
pub struct AccountWatch {
    mailbox: Arc<Mailbox<AccountNews>>,
}

#[uniffi::export]
impl AccountWatch {
    pub fn stop(&self) {
        self.mailbox.stop();
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Signed {
    #[serde(flatten)]
    pub at: SignedIn,
}

/// A phone that this one compared digits with.
#[derive(Clone, Serialize, Deserialize)]
struct OwnPhone {
    key: String,
    name: String,
    /// When they compared. A removal from before then says nothing about it.
    #[serde(default)]
    compared: Millis,
}

/// A removal that this phone signed or obeyed, and the computers that still have to hear it.
#[derive(Clone, Serialize, Deserialize)]
struct Sent {
    removal: Removal,
    #[serde(default)]
    waiting: Vec<String>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Written {
    /// The account that `mine` belongs to.
    account: String,
    mine: Vec<OwnPhone>,
    /// Computers and phones that were removed. A grant doesn't bring one of them back.
    removed: Vec<String>,
    removals: Vec<Sent>,
    devices: Vec<Listed>,
    /// What was signed for the other phones last: a digest, and when.
    given: Option<(String, Millis)>,
}

impl Written {
    /// What outlives a sign-in: what was removed, every removal with who still has to hear of it,
    /// and the phones that this one compared digits with, for the next sign-in to the same account.
    /// A removal that everybody has heard stays too: our server still lists it, and one forgotten
    /// here would be obeyed again, on a computer that may have been added again since.
    fn left(&mut self) -> Written {
        Written {
            account: std::mem::take(&mut self.account),
            mine: std::mem::take(&mut self.mine),
            removed: std::mem::take(&mut self.removed),
            removals: std::mem::take(&mut self.removals),
            ..Written::default()
        }
    }
}

pub(crate) struct Account {
    signed: Mutex<Option<Signed>>,
    written: Mutex<Written>,
    /// One refresh at a time.
    one: tokio::sync::Mutex<()>,
    watchers: Mutex<Vec<Weak<Mailbox<AccountNews>>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Account {
    pub(crate) fn load(folder: &Folder, secrets: &Secrets) -> Account {
        Account {
            signed: Mutex::new(secrets.account().ok().flatten()),
            written: Mutex::new(folder.read(WRITTEN).unwrap_or_default()),
            one: tokio::sync::Mutex::new(()),
            watchers: Mutex::default(),
        }
    }

    pub(crate) fn signed(&self) -> Option<Signed> {
        lock(&self.signed).clone()
    }
}

fn change(shared: &Shared, change: impl FnOnce(&mut Written)) {
    {
        let mut written = lock(&shared.account.written);
        change(&mut written);
        shared.folder.write(WRITTEN, &*written);
    }
    tell(shared);
}

fn card(shared: &Shared) -> AccountCard {
    let written = lock(&shared.account.written).clone();
    let model = shared.model();
    let mut waiting: Vec<String> = written
        .removals
        .iter()
        .flat_map(|sent| sent.waiting.iter().map(|machine| model.name_of(machine)))
        .collect();
    waiting.sort();
    waiting.dedup();
    let Some(signed) = shared.account.signed() else {
        return AccountCard { waiting, ..AccountCard::default() };
    };
    let me = shared.net.key().public().to_string();
    let joined = written.devices.iter().find(|device| device.key == me).map(|device| device.added);
    let devices = written
        .devices
        .iter()
        .filter(|device| device.key != me)
        .map(|device| {
            let computer = device.kind == "machine";
            let here = if computer {
                let found = model.machines.iter().find(|record| record.machine.id == device.key);
                found.is_some_and(|record| !record.removed)
            } else {
                written.mine.iter().any(|phone| phone.key == device.key)
            };
            let name = plain_name(&device.name, if computer { "Computer" } else { "Phone" });
            let newer = joined.is_some_and(|joined| device.added > joined);
            AccountDevice { id: device.key.clone(), name, computer, here, newer }
        })
        .collect();
    AccountCard { email: Some(signed.at.email), devices, waiting }
}

pub(crate) fn tell(shared: &Shared) {
    let card = card(shared);
    let mut watchers = lock(&shared.account.watchers);
    watchers.retain(|watcher| watcher.strong_count() > 0);
    for watcher in watchers.iter().filter_map(Weak::upgrade) {
        watcher.post(AccountNews(card.clone()));
    }
}

fn trouble(error: AccountError) -> Trouble {
    match error {
        AccountError::Unreachable => Trouble::NoAnswer { text: error.to_string() },
        AccountError::WrongCode | AccountError::CodeGone => {
            Trouble::BadCode { text: error.to_string() }
        }
        _ => Trouble::here(error.to_string()),
    }
}

/// Our server, over the endpoint of the app, which also has to be kept while it is used.
async fn server(shared: &Shared) -> Result<(Arc<Bound>, Accounts), Trouble> {
    let endpoint = shared.net.endpoint().await?;
    let server = Accounts::new(&endpoint);
    Ok((endpoint, server))
}

fn signed(shared: &Shared) -> Result<Signed, Trouble> {
    shared.account.signed().ok_or_else(|| Trouble::here("Sign in first."))
}

async fn send_code(shared: &Shared, email: &str) -> Result<(), Trouble> {
    let (_endpoint, server) = server(shared).await?;
    server.send_code(shared.net.key(), email.trim()).await.map_err(trouble)
}

async fn sign_in(shared: &Arc<Shared>, email: &str, code: &str) -> Result<AccountCard, Trouble> {
    let (_endpoint, server) = server(shared).await?;
    let name = plain_name(&shared.setup.phone, "Phone");
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let email = email.trim().to_lowercase();
    let mut at =
        server.sign_in(shared.net.key(), &email, &code, "phone", &name).await.map_err(trouble)?;
    // The address as the person typed it, not as the server says it.
    at.email = email;
    let signed = Signed { at };
    shared.secrets.set_account(Some(&signed))?;
    let account = signed.at.account.clone();
    *lock(&shared.account.signed) = Some(signed);
    change(shared, |written| {
        *written = written.left();
        if written.account != account {
            written.mine.clear();
            written.account = account;
        }
    });
    // Waits for it, so that the screen that comes next knows who else is there.
    let _ = sync::refresh(shared).await;
    Ok(card(shared))
}

/// Forgets the sign-in here. What this phone was let into stays. After another device took it off,
/// whoever signs in here next compares digits again.
fn forget_sign_in(shared: &Shared, taken_off: bool) {
    if let Err(error) = shared.secrets.set_account(None) {
        eprintln!("kr-core: {error}");
    }
    *lock(&shared.account.signed) = None;
    change(shared, |written| {
        *written = written.left();
        if taken_off {
            written.mine.clear();
        }
    });
}

async fn sign_out(shared: &Shared) -> Result<(), Trouble> {
    let Some(signed) = shared.account.signed() else { return Ok(()) };
    // Only once our server has heard it, so that nothing of a phone that says it left stays there.
    let (_endpoint, server) = server(shared).await?;
    let taken_off = match server.leave(shared.net.key(), &signed.at).await {
        Ok(()) => false,
        Err(AccountError::SignedOut) => true,
        Err(error) => return Err(trouble(error)),
    };
    forget_sign_in(shared, taken_off);
    Ok(())
}

async fn delete(shared: &Shared) -> Result<(), Trouble> {
    let signed = signed(shared)?;
    let (_endpoint, server) = server(shared).await?;
    server.delete(shared.net.key(), &signed.at).await.map_err(trouble)?;
    forget_sign_in(shared, false);
    Ok(())
}

/// A computer that was removed here, so that no grant brings it back.
pub(crate) fn removed_here(shared: &Shared, key: &str) {
    change(shared, |written| put_removed(written, key));
}

/// A computer or phone that the person let in on purpose.
pub(crate) fn let_in_again(shared: &Shared, key: &str) {
    change(shared, |written| written.removed.retain(|removed| removed != key));
}

/// A phone that this one compared digits with.
fn met(shared: &Shared, key: &str, name: &str) {
    change(shared, |written| {
        written.removed.retain(|removed| removed != key);
        written.mine.retain(|phone| phone.key != key);
        let phone = OwnPhone { key: key.to_owned(), name: name.to_owned(), compared: now() };
        written.mine.push(phone);
        written.given = None;
    });
}

fn put_removed(written: &mut Written, key: &str) {
    if !written.removed.iter().any(|removed| removed == key) {
        written.removed.push(key.to_owned());
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Core {
    /// The account as it is, and again whenever it changes.
    pub fn watch_account(&self, listener: Arc<dyn AccountListener>) -> Arc<AccountWatch> {
        let mailbox = Arc::new(Mailbox::new(move |AccountNews(card)| listener.account(card)));
        mailbox.post(AccountNews(card(&self.shared)));
        lock(&self.shared.account.watchers).push(Arc::downgrade(&mailbox));
        Arc::new(AccountWatch { mailbox })
    }

    /// Mails a six digit code to the address.
    pub async fn send_code(&self, email: String) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { send_code(&shared, &email).await }).await
    }

    /// Returns the account as it is then: the watcher may hear of it a moment later.
    pub async fn sign_in(&self, email: String, code: String) -> Result<AccountCard, Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { sign_in(&shared, &email, &code).await }).await
    }

    pub async fn sign_out(&self) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { sign_out(&shared).await }).await
    }

    /// Deletes the account on our server. Computers and phones keep what they were let into.
    pub async fn delete_account(&self) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { delete(&shared).await }).await
    }

    /// Looks now, for example when a notification says that something joined.
    pub async fn refresh_account(&self) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { sync::refresh(&shared).await }).await
    }

    /// Takes a computer or phone off the account and off the other devices.
    pub async fn remove_device(&self, device: String) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { sync::remove(&shared, &device).await }).await
    }

    /// Adds a computer of the account, by comparing digits.
    pub fn add_computer(&self, device: String, listener: Arc<dyn JoinListener>) -> Arc<Joining> {
        join::start(self.shared.clone(), join::With::Computer(device), listener)
    }

    /// Lets a new phone of the account in, by comparing digits.
    pub fn add_phone(&self, device: String, listener: Arc<dyn JoinListener>) -> Arc<Joining> {
        join::start(self.shared.clone(), join::With::NewPhone(device), listener)
    }

    /// Waits for a phone of the account to let this one in. Stop it when the screen goes.
    pub fn wait_to_be_added(&self, listener: Arc<dyn JoinListener>) -> Arc<Joining> {
        join::start(self.shared.clone(), join::With::Waiting, listener)
    }
}
