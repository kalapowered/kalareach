// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What our server does for accounts. A test can change what it keeps, to play a server that lies.

use super::{Request, signed};
use crate::account::{Listed, Listing};
use kr_wire::{Grant, Removal};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard};

/// The code that every mail has here.
pub const CODE: &str = "123456";
/// The most devices that an account takes.
pub const MOST_DEVICES: usize = 20;

#[derive(Default)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub devices: Vec<Listed>,
    pub grants: Vec<Grant>,
    pub removals: Vec<Removal>,
    /// The server doesn't answer the devices of this account.
    pub down: bool,
    /// How many requests it left unanswered so.
    pub refused: u32,
}

#[derive(Default)]
pub struct Book {
    pub accounts: Vec<Account>,
    /// The sign-in of each key.
    tokens: HashMap<String, String>,
    made: u64,
}

static BOOK: LazyLock<Mutex<Book>> = LazyLock::new(Mutex::default);

/// What the server keeps, for as long as the result is held.
pub fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Book {
    pub fn account(&mut self, email: &str) -> &mut Account {
        self.accounts.iter_mut().find(|account| account.email == email).expect("an account")
    }
}

fn refuse(status: &'static str, word: &str) -> (&'static str, String) {
    (status, json!({ "error": word }).to_string())
}

pub(super) fn handle(request: &Request, now: u64) -> (&'static str, String) {
    let Some((key, _)) = signed(request, now) else {
        return refuse("401 Unauthorized", "signature");
    };
    let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
    let word = |name: &str| body[name].as_str().unwrap_or_default().to_owned();
    let mut book = book();
    let path = request.path.strip_prefix("/api/v1").unwrap_or_default();
    match (request.method.as_str(), path) {
        ("POST", "/signin") => return ("200 OK", "{}".into()),
        ("POST", "/signin/code") => {
            if word("code") != CODE {
                return refuse("400 Bad Request", "wrong_code");
            }
            book.made += 1;
            let made = book.made;
            let email = word("email").to_lowercase();
            if !book.accounts.iter().any(|account| account.email == email) {
                let id = format!("{made:032x}");
                book.accounts.push(Account { id, email: email.clone(), ..Account::default() });
            }
            let token = format!("token-{made}");
            let account = book.account(&email);
            account.devices.retain(|device| device.key != key);
            let alone = body["signout"] == true;
            if account.devices.len() >= MOST_DEVICES && !alone {
                return refuse("409 Conflict", "full");
            }
            let out: Vec<Listed> =
                if alone { account.devices.drain(..).collect() } else { Vec::new() };
            if alone {
                account.grants.clear();
            }
            for device in out {
                book.tokens.remove(&device.key);
            }
            book.tokens.insert(key.clone(), token.clone());
            let account = book.account(&email);
            let (kind, name) = (word("kind"), word("name"));
            let listed = Listed { key, kind, name, added: now, phones: None };
            account.devices.push(listed);
            let answer = json!({ "account": account.id, "email": email, "token": token });
            return ("200 OK", answer.to_string());
        }
        _ => {}
    }
    let token = request.headers.get("authorization").and_then(|a| a.strip_prefix("Bearer "));
    let signed_in = token.is_some() && book.tokens.get(&key).map(String::as_str) == token;
    let mine = book.accounts.iter().position(|a| a.devices.iter().any(|d| d.key == key));
    let Some(mine) = mine.filter(|_| signed_in) else {
        // A device that was taken off hears what else was removed there.
        let left = book.accounts.iter().find(|a| a.removals.iter().any(|r| r.removed == key));
        let removals = left.map(|account| account.removals.clone()).unwrap_or_default();
        let said = json!({ "error": "signed_out", "removals": removals });
        return ("401 Unauthorized", said.to_string());
    };
    let account = &mut book.accounts[mine];
    if account.down {
        account.refused += 1;
        return refuse("503 Service Unavailable", "unavailable");
    }
    match (request.method.as_str(), path) {
        ("POST", "/account") => {
            // Who can get into a computer, as it says itself.
            if let Ok(phones) = serde_json::from_value(body["phones"].clone())
                && let Some(computer) = account.devices.iter_mut().find(|d| d.key == key)
                && computer.kind == "machine"
            {
                computer.phones = Some(phones);
            }
            let listing = Listing {
                account: account.id.clone(),
                email: account.email.clone(),
                devices: account.devices.clone(),
                grants: account.grants.clone(),
                removals: account.removals.clone(),
            };
            return ("200 OK", serde_json::to_string(&listing).unwrap_or_default());
        }
        ("PUT", "/account/grants") => {
            let grants: Vec<Grant> =
                serde_json::from_value(body["grants"].clone()).unwrap_or_default();
            account.grants.retain(|grant| grant.signer != key);
            account.grants.extend(grants);
        }
        ("POST", "/account/remove") => {
            let Ok(removal) = serde_json::from_value::<Removal>(body["removal"].clone()) else {
                return refuse("400 Bad Request", "bad_request");
            };
            let gone = removal.removed.clone();
            account.devices.retain(|device| device.key != gone);
            account.grants.retain(|g| g.signer != gone && g.phone != gone && g.computer != gone);
            account.removals.push(removal);
            book.tokens.remove(&gone);
        }
        ("DELETE", "/account/device") => {
            account.devices.retain(|device| device.key != key);
            account.grants.retain(|g| g.signer != key && g.phone != key && g.computer != key);
            book.tokens.remove(&key);
        }
        ("DELETE", "/account") => {
            book.accounts.remove(mine);
        }
        // Everybody is signed out. The removals stay, for a computer that was off.
        ("POST", "/account/signout") => {
            account.grants.clear();
            let devices: Vec<Listed> = account.devices.drain(..).collect();
            for device in devices {
                book.tokens.remove(&device.key);
            }
        }
        _ => return refuse("404 Not Found", "not_found"),
    }
    ("200 OK", "{}".into())
}
