// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Signing in on the phone. Our server says who is on the account and holds what phones signed;
//! this phone believes only digits that its person compared and signatures of phones that it
//! compared digits with. `docs/accounts.md` has the rules.

mod card;
mod join;
mod sync;

pub use card::{AccountCard, AccountDevice, HowCut, Waiting};
pub use join::{JoinListener, JoinStep, Joining};
pub(crate) use sync::{heed, keep_fresh, refresh, send};

use crate::core::Core;
use crate::mailbox::{Mailbox, News};
use crate::model::now;
use crate::net::Bound;
use crate::shared::Shared;
use crate::store::{Folder, Secrets};
use crate::trouble::Trouble;
use kr_net::{AccountError, Accounts, CLOCKS, Listed, SignedIn, plain_name};
use kr_wire::{Grant, Millis, Removal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

const WRITTEN: &str = "account.json";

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

/// Another phone let this one in, and nobody has tapped Done here yet. Until then nothing that came
/// from it is used and this phone signs it into nothing: it can't tell whose phone that was.
#[derive(Clone, Serialize, Deserialize)]
struct LetIn {
    key: String,
    name: String,
    /// When the number was tapped there, which a removal made after it outranks.
    at: Millis,
    grants: Vec<Grant>,
}

/// A removal that this phone signed or obeyed, and the computers that still have to hear it.
#[derive(Clone, Serialize, Deserialize)]
struct Sent {
    removal: Removal,
    #[serde(default)]
    waiting: Vec<String>,
    /// The name of the phone that was removed. Nothing for a computer.
    #[serde(default)]
    phone: Option<String>,
    /// The computers that were on the account when this phone removed it, by key and name. Those
    /// that it isn't in are asked to look at the account.
    #[serde(default)]
    computers: BTreeMap<String, String>,
    /// What was removed was listed as a computer, and no computer says that it can get into it.
    /// The computers are told all the same, since our server may call a phone a computer, but
    /// nobody is asked to type anything for it.
    #[serde(default)]
    quiet: bool,
    /// Our server hasn't heard of it yet. It is told at every look until it has.
    #[serde(default)]
    unsaid: bool,
    /// Computers that have looked at the account for it. Whether one took the phone off, its next
    /// list says.
    #[serde(default)]
    looked: Vec<String>,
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
    /// Removals by phones that aren't this phone's own that it has taken into account: the key
    /// and when each was made.
    dropped: Vec<(String, Millis)>,
    devices: Vec<Listed>,
    /// What was signed for the other phones last: a digest, and when.
    given: Option<(String, Millis)>,
    let_in: Option<LetIn>,
    /// The person said that the phone that let this one in wasn't theirs. Until the account has
    /// signed everybody out, nothing of it is used and nothing is signed.
    unwanted: bool,
    /// When a wrong number was last tapped to let a new phone in.
    guessed: Millis,
    /// Removals of computers that had signed in again since, by key and when each was made. They
    /// stay without effect, also once such a computer is off the account.
    rejoined: Vec<(String, Millis)>,
    /// "That wasn't me" found this phone signed out already, so others may still be signed in to
    /// this address. Said until the person puts it away: it is often found while nobody is
    /// looking.
    unsure: Option<String>,
    /// Computers that didn't take a removal. Said until one does there, or the person puts the
    /// line away.
    kept: Vec<Kept>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    computer: String,
    removed: String,
    /// The names, for the line.
    phone: String,
    name: String,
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
            dropped: std::mem::take(&mut self.dropped),
            guessed: self.guessed,
            rejoined: std::mem::take(&mut self.rejoined),
            unsure: self.unsure.clone(),
            kept: std::mem::take(&mut self.kept),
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
    /// The computers that couldn't be reached at the last try.
    off: Mutex<BTreeSet<String>>,
    /// The disk didn't take the last write of the file.
    unkept: AtomicBool,
    /// How many comparisons wait for another phone to dial this one.
    waiting: Mutex<u32>,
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
            off: Mutex::default(),
            unkept: AtomicBool::new(false),
            waiting: Mutex::default(),
        }
    }

    pub(crate) fn signed(&self) -> Option<Signed> {
        lock(&self.signed).clone()
    }
}

/// False if the disk didn't take it. The file is then written again until it does.
fn keep(shared: &Shared, change: impl FnOnce(&mut Written)) -> bool {
    let mut written = lock(&shared.account.written);
    change(&mut written);
    let kept = shared.folder.write(WRITTEN, &*written);
    shared.account.unkept.store(!kept, Ordering::Relaxed);
    kept
}

/// Keeps a change and tells the screens.
fn change(shared: &Shared, change: impl FnOnce(&mut Written)) -> bool {
    let kept = keep(shared, change);
    tell(shared);
    kept
}

pub(crate) fn tell(shared: &Shared) {
    // Held while the card is made, so that an older card isn't posted after a newer one.
    let mut watchers = lock(&shared.account.watchers);
    let card = card::card(shared);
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
        AccountError::Full => Trouble::Full { text: error.to_string() },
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

async fn sign_in(
    shared: &Arc<Shared>,
    email: &str,
    code: &str,
    alone: bool,
) -> Result<AccountCard, Trouble> {
    let (_endpoint, server) = server(shared).await?;
    let name = plain_name(&shared.setup.phone, "Phone");
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    let email = email.trim().to_lowercase();
    let key = shared.net.key();
    let mut at =
        server.sign_in(key, &email, &code, "phone", &name, alone).await.map_err(trouble)?;
    // The address as the person typed it, not as the server says it.
    at.email = email;
    let signed = Signed { at };
    shared.secrets.set_account(Some(&signed))?;
    let account = signed.at.account.clone();
    *lock(&shared.account.signed) = Some(signed);
    keep(shared, |written| {
        *written = written.left();
        if written.account != account {
            written.mine.clear();
            written.account = account;
        }
    });
    // Waits for it, so that the screen that comes next knows who else is there. Nothing is told
    // before: a card without the list would say that there is no computer.
    let _ = sync::refresh(shared).await;
    tell(shared);
    Ok(card::card(shared))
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

/// A computer that the person let this phone into, on purpose.
pub(crate) fn let_in_again(shared: &Shared, key: &str) {
    change(shared, |written| written.removed.retain(|removed| removed != key));
    got_computer(shared, key);
}

/// This phone is in one more computer, which has to hear of the phones that were removed. Only
/// once there is a task for it: a computer without one counts as having nothing to hear.
fn got_computer(shared: &Shared, key: &str) {
    change(shared, |written| {
        let mut removals = std::mem::take(&mut written.removals);
        for sent in removals.iter_mut().filter(|sent| sent.phone.is_some()) {
            if !sent.waiting.iter().any(|waits| waits == key)
                && !let_back_in(written, &sent.removal)
            {
                sent.waiting.push(key.to_owned());
            }
        }
        written.removals = removals;
    });
}

/// Whether the person compared digits with a phone since it was removed: the removal was about
/// the time before. Nothing that our server says can do that.
fn let_back_in(written: &Written, removal: &Removal) -> bool {
    let mut mine = written.mine.iter();
    mine.any(|phone| phone.key == removal.removed && phone.compared > removal.made + CLOCKS)
}

/// Whether the phone that signed it had been removed and is back since then: whoever had it
/// meanwhile may have signed it. One that this phone saw before it was back is known by that,
/// whatever time it gives.
fn signed_while_out(written: &Written, removal: &Removal) -> bool {
    let signer = &removal.signer;
    let out = |key: &String| key == signer;
    let was_out = written.removals.iter().any(|sent| out(&sent.removal.removed))
        || written.dropped.iter().any(|(key, _)| out(key));
    let mut seen = written.dropped.iter();
    let mut mine = written.mine.iter();
    was_out
        && (seen.any(|(key, made)| *key == removal.removed && *made == removal.made)
            || mine.any(|phone| out(&phone.key) && phone.compared > removal.made))
}

/// A phone that this one compared digits with.
fn met(shared: &Shared, key: &str, name: &str) {
    change(shared, |written| meet(written, key, name, now()));
}

fn meet(written: &mut Written, key: &str, name: &str, compared: Millis) {
    written.removed.retain(|removed| removed != key);
    written.mine.retain(|phone| phone.key != key);
    written.mine.push(OwnPhone { key: key.to_owned(), name: name.to_owned(), compared });
    written.given = None;
}

/// For so long after a wrong number no new phone is let in, so that nobody can try the numbers one
/// after another.
const HOLD: Millis = 10 * 60_000;

fn held(written: &Written) -> bool {
    written.guessed != 0 && now().abs_diff(written.guessed) < HOLD
}

pub(super) fn held_back(shared: &Shared) -> bool {
    held(&lock(&shared.account.written))
}

fn hold_back(shared: &Shared) {
    change(shared, |written| written.guessed = now());
}

fn keep_let_in(shared: &Shared, key: &str, name: &str, grants: Vec<Grant>) {
    let let_in = LetIn { key: key.to_owned(), name: name.to_owned(), at: now(), grants };
    change(shared, |written| written.let_in = Some(let_in));
}

/// Whether the account lists `key` as a phone that was on it before this one. Only such a phone
/// lets this one in: one that signed in afterwards isn't a phone the person had.
fn older_phone(shared: &Shared, key: &str) -> bool {
    let me = shared.net.key().public().to_string();
    let written = lock(&shared.account.written);
    let added = |key: &str| {
        let phone = written.devices.iter().find(|d| d.key == key && d.kind == "phone");
        phone.map(|phone| phone.added)
    };
    let older = matches!((added(key), added(&me)), (Some(theirs), Some(mine)) if theirs < mine);
    // Nor a second one while the first still waits for Done.
    older && !written.unwanted && written.let_in.is_none()
}

/// The person saw which phone let this one in and it was them, so what it gave is used.
fn confirm_let_in(shared: &Arc<Shared>) {
    let mut taken = None;
    // In one write, so that the screen can't come back after Done.
    change(shared, |written| {
        taken = written.let_in.take();
        if let Some(let_in) = &taken {
            meet(written, &let_in.key, &let_in.name, let_in.at);
        }
    });
    let Some(let_in) = taken else { return };
    // The computers come by themselves: some may be off.
    let shared = shared.clone();
    shared.handle.clone().spawn(async move {
        {
            // Not beside a refresh, which takes them too.
            let _one = shared.account.one.lock().await;
            sync::take(&shared, &let_in.grants).await;
        }
        let _ = sync::refresh(&shared).await;
    });
}

/// Somebody else is in the account. What came is thrown away at once, then everybody is signed out
/// of the account, this phone too. If our server can't be told, the next look at the account does.
async fn reject_let_in(shared: &Shared) -> Result<(), Trouble> {
    // Not beside a refresh, which could say it at the same time and make one of the two look late.
    let _one = shared.account.one.lock().await;
    if shared.account.signed().is_none() {
        change(shared, |written| {
            written.let_in = None;
            written.unsure.get_or_insert_default();
        });
        return Err(Trouble::here(GONE_ALREADY));
    }
    change(shared, |written| {
        written.let_in = None;
        written.unwanted = true;
    });
    sign_everybody_out(shared).await
}

/// Said when our server no longer knew this phone, so nothing that it said counted: somebody may
/// have removed it first.
const GONE_ALREADY: &str = "This phone had already been signed out, so others may still be signed \
    in. Change your email password, then sign in and delete the account.";
const LATER: &str = "Everybody is signed out as soon as this phone can reach KalaReach. Change \
    your email password.";

async fn sign_everybody_out(shared: &Shared) -> Result<(), Trouble> {
    let Some(signed) = shared.account.signed() else { return Ok(()) };
    let Ok((_endpoint, server)) = server(shared).await else {
        return Err(Trouble::here(LATER));
    };
    let said = server.sign_out_all(shared.net.key(), &signed.at).await;
    match said {
        Ok(()) => forget_sign_in(shared, true),
        Err(AccountError::SignedOut) => {
            change(shared, |written| written.unsure = Some(signed.at.email.clone()));
            forget_sign_in(shared, true);
            return Err(Trouble::here(GONE_ALREADY));
        }
        Err(_) => return Err(Trouble::here(LATER)),
    }
    Ok(())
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
        mailbox.post(AccountNews(card::card(&self.shared)));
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
        self.on_runtime(async move { sign_in(&shared, &email, &code, false).await }).await
    }

    /// `sign_in` after `Trouble::Full`, once the person has said so: signs every other computer
    /// and phone out of the account and this one in. The same code is still good.
    pub async fn sign_in_alone(&self, email: String, code: String) -> Result<AccountCard, Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { sign_in(&shared, &email, &code, true).await }).await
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

    /// "Done" on a phone that another one let in: see `AccountCard::let_in`.
    pub fn confirm_let_in(&self) {
        confirm_let_in(&self.shared);
    }

    /// "That wasn't me" there: nothing of the other phone is used, and every device is signed out
    /// of the account. An error says that our server has yet to hear it: see
    /// `AccountCard::signing_out`.
    pub async fn reject_let_in(&self) -> Result<(), Trouble> {
        let shared = self.shared.clone();
        self.on_runtime(async move { reject_let_in(&shared).await }).await
    }

    /// Puts `AccountCard::warning` away.
    pub fn dismiss_warning(&self) {
        change(&self.shared, |written| written.unsure = None);
    }

    /// Puts a line of `AccountCard::waiting` away: one that says that a computer keeps a phone.
    pub fn hide_waiting(&self, line: Waiting) {
        change(&self.shared, |written| {
            written.kept.retain(|kept| kept.phone != line.phone || kept.name != line.computer);
        });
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
