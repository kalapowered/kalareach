// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A real `kr main` and the apps' core on one account, against a relay and a server on this
//! computer. Then the server lies, a sign-in code is stolen, an old approval comes back and a
//! removed phone returns, and none of them gets in.

#![cfg(unix)]

// Not everything that the other tests need.
#[allow(dead_code)]
mod machine;

use kr_core::*;
use kr_net::iroh::{Endpoint, EndpointId, SecretKey};
use kr_net::{JoinError, Me, address, answer, dial, show_grant, sign_grant, sign_removal, testing};
use kr_wire::{Grant, JOIN_ALPN, Removal};
use machine::{Machine, SOON, Socket, read, write};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const EMAIL: &str = "riley@example.com";

#[derive(Default)]
struct Keychain(Mutex<HashMap<String, Vec<u8>>>);

impl SecretStore for Keychain {
    fn load(&self, name: String) -> Result<Option<Vec<u8>>, Unreadable> {
        Ok(self.0.lock().unwrap().get(&name).cloned())
    }
    fn save(&self, name: String, value: Vec<u8>) -> bool {
        self.0.lock().unwrap().insert(name, value);
        true
    }
    fn delete(&self, name: String) {
        self.0.lock().unwrap().remove(&name);
    }
}

#[derive(Default)]
struct Seen {
    cards: Mutex<Vec<MachineCard>>,
    account: Mutex<AccountCard>,
    step: Mutex<Option<JoinStep>>,
}

impl MachinesListener for Seen {
    fn machines(&self, machines: Vec<MachineCard>) {
        *self.cards.lock().unwrap() = machines;
    }
    fn ask_over(&self, _machine: String, _ask: String, _over: kr_wire::AskOver) {}
}

impl AccountListener for Seen {
    fn account(&self, account: AccountCard) {
        *self.account.lock().unwrap() = account;
    }
}

impl JoinListener for Seen {
    fn step(&self, step: JoinStep) {
        *self.step.lock().unwrap() = Some(step);
    }
}

struct Phone {
    core: Arc<Core>,
    keys: Arc<Keychain>,
    seen: Arc<Seen>,
    _watches: (Arc<Watch>, Arc<AccountWatch>),
}

impl Phone {
    fn new(machine: &Machine, folder: &str, name: &str, keys: Arc<Keychain>) -> Phone {
        let setup = CoreSetup {
            folder: machine.home.join(folder).to_string_lossy().into_owned(),
            phone: name.into(),
            system: "iOS 27.2".into(),
            version: "0.1.0 (1)".into(),
        };
        let core = Core::new(setup, keys.clone()).expect("a core");
        let seen = Arc::new(Seen::default());
        let watches = (core.watch_machines(seen.clone()), core.watch_account(seen.clone()));
        core.active(true);
        Phone { core, keys, seen, _watches: watches }
    }

    async fn sign_in(&self) {
        self.core.send_code(EMAIL.into()).await.expect("a code is mailed");
        self.core.sign_in(EMAIL.into(), testing::CODE.into()).await.expect("signed in");
    }

    fn key(&self) -> SecretKey {
        let bytes = self.keys.load("key".into()).unwrap().expect("a key");
        SecretKey::from_bytes(&bytes.try_into().expect("32 bytes"))
    }

    fn id(&self) -> String {
        self.key().public().to_string()
    }

    fn connected(&self) -> bool {
        self.seen.cards.lock().unwrap().first().is_some_and(|c| c.link == MachineLink::Connected)
    }

    fn account(&self) -> AccountCard {
        self.seen.account.lock().unwrap().clone()
    }

    fn step(&self) -> Option<JoinStep> {
        self.seen.step.lock().unwrap().clone()
    }

    /// The three numbers on its screen, once it shows them.
    async fn numbers(&self) -> Vec<String> {
        wait("the numbers", || matches!(self.step(), Some(JoinStep::Pick { .. }))).await;
        let Some(JoinStep::Pick { numbers, .. }) = self.step() else { unreachable!() };
        numbers
    }

    async fn ended(&self) -> JoinStep {
        let done = |step| matches!(step, Some(JoinStep::Done { .. } | JoinStep::Failed { .. }));
        wait("the comparison", || done(self.step())).await;
        self.step().expect("a step")
    }
}

async fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let started = Instant::now();
    while !until() {
        assert!(started.elapsed() < SOON, "waited too long for {what}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// One request to `kr main` and what it says back.
fn ask(machine: &Machine, to: Value) -> Value {
    let mut socket = machine.socket();
    write(&mut socket, &to);
    read(&mut socket).expect("an answer")
}

fn sign_in_machine(machine: &Machine) {
    for to in [
        json!({"to": "sign_in", "email": EMAIL}),
        json!({"to": "sign_in_code", "email": EMAIL, "code": testing::CODE}),
    ] {
        let said = ask(machine, to);
        assert_eq!(said["got"]["got"], "done", "{said}");
    }
}

/// The keys of the phones that can get in.
fn phones(machine: &Machine) -> usize {
    ask(machine, json!({"to": "status"}))["status"]["phones"].as_array().expect("a list").len()
}

/// `kr pair`, until it shows the code.
fn showing(machine: &Machine) -> Socket {
    machine.show_code().0
}

/// The digits that the computer's screen shows.
fn digits(socket: &mut Socket) -> String {
    loop {
        let news = read(socket).expect("news from kr pair")["news"].clone();
        if news["news"] == "compare" {
            return news["digits"].as_str().expect("digits").to_owned();
        }
    }
}

fn spaced(digits: &str) -> String {
    format!("{} {}", &digits[..3], &digits[3..])
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

/// A phone adds a computer, with a person at both who see the same digits.
async fn add(phone: &Phone, machine: &Machine, computer: &str) {
    let mut pair = showing(machine);
    let account = testing::book().account(EMAIL).id.clone();
    assert!(turned_away(computer, &"0".repeat(32)).await, "another account");
    let joining = phone.core.add_computer(computer.into(), phone.seen.clone());
    let digits = digits(&mut pair);
    let numbers = phone.numbers().await;
    assert!(numbers.contains(&spaced(&digits)), "{numbers:?} {digits}");
    let mut other = showing(machine);
    assert!(turned_away(computer, &account).await, "a second comparison at once");
    // An answer typed in another terminal says nothing about these digits.
    write(&mut other, &json!({"to": "confirm", "yes": false}));
    drop(other);
    joining.pick(spaced(&digits));
    write(&mut pair, &json!({"to": "confirm", "yes": true}));
    assert!(matches!(phone.ended().await, JoinStep::Done { .. }), "{:?}", phone.step());
}

/// Whether the computer turns away a comparison that names this account.
async fn turned_away(computer: &str, account: &str) -> bool {
    let key = SecretKey::from_bytes(&[5; 32]);
    let endpoint = endpoint(&key, &[]).await;
    let computer: EndpointId = computer.parse().expect("a key");
    let connection = endpoint.connect(address(computer), JOIN_ALPN).await.expect("connects");
    let me = Me { account: account.into(), name: "Phone".into(), system: "Linux".into() };
    let answer = dial(&connection, endpoint.id(), &me).await;
    let turned = matches!(answer, Err(JoinError::NotWaiting));
    endpoint.close().await;
    turned
}

/// Whoever has nothing but the server, with a key of their own.
async fn endpoint(key: &SecretKey, accept: &[&[u8]]) -> Endpoint {
    kr_net::endpoint(key.clone(), accept).await.expect("an endpoint")
}

/// Shows a grant to the computer, and whether it let the key in.
async fn shows(key: &SecretKey, computer: &str, grant: Grant) -> bool {
    let endpoint = endpoint(key, &[]).await;
    let computer: EndpointId = computer.parse().expect("a key");
    let connection = endpoint.connect(address(computer), JOIN_ALPN).await.expect("connects");
    let answer = show_grant(&connection, grant).await;
    endpoint.close().await;
    answer.is_ok()
}

fn grant(account: &str, phone: &SecretKey, computer: &str, pairing: &str, made: u64) -> Grant {
    Grant {
        account: account.to_owned(),
        phone: phone.public().to_string(),
        computer: computer.to_owned(),
        pairing: pairing.to_owned(),
        made,
        phone_name: "Phone".into(),
        computer_name: "Computer".into(),
        signer: String::new(),
        sig: String::new(),
    }
}

/// A server that lists its own key as the computer and passes the comparison on to the real one.
/// Returns the digits on the real computer's screen and the numbers on the phone's.
async fn in_the_middle(phone: &Phone, machine: &Machine, computer: &str) -> (String, Vec<String>) {
    let fake = SecretKey::from_bytes(&[7; 32]);
    let fake_id = fake.public().to_string();
    let account = {
        let mut book = testing::book();
        let account = book.account(EMAIL);
        let mut listed = account.devices.iter().find(|d| d.key == computer).unwrap().clone();
        listed.key = fake_id.clone();
        account.devices.push(listed);
        account.id.clone()
    };
    let theirs = endpoint(&fake, &[JOIN_ALPN]).await;
    let mut pair = showing(machine);
    phone.core.refresh_account().await.expect("listed");
    let joining = phone.core.add_computer(fake_id.clone(), phone.seen.clone());
    let from_phone = theirs.accept().await.expect("the phone").await.expect("connects");
    let mut stream = kr_net::Stream::accept(&from_phone).await.expect("a stream");
    let start = stream.next().await.expect("a start");
    let me = Me { account: account.clone(), name: "Computer".into(), system: "Linux".into() };
    let real: EndpointId = computer.parse().unwrap();
    let to_computer = theirs.connect(address(real), JOIN_ALPN).await.expect("connects");
    let (to_phone, onward) = tokio::join!(
        answer(stream, start, theirs.id(), &me, "made-up"),
        dial(&to_computer, theirs.id(), &me),
    );
    let (_to_phone, _onward) = (to_phone.expect("the phone"), onward.expect("the computer"));
    let digits = digits(&mut pair);
    let numbers = phone.numbers().await;
    // The person sees neither of the other screen's numbers, so they say no on the computer.
    write(&mut pair, &json!({"to": "confirm", "yes": false}));
    joining.stop();
    theirs.close().await;
    testing::book().account(EMAIL).devices.retain(|d| d.key != fake_id);
    (digits, numbers)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_lets_devices_find_each_other_and_a_server_that_lies_gets_nobody_in() {
    let machine = Machine::start();
    sign_in_machine(&machine);

    let first = Phone::new(&machine, "first", "Riley's iPhone", Arc::default());
    first.sign_in().await;
    let listed = first.account();
    assert_eq!(listed.email.as_deref(), Some(EMAIL));
    let computer = listed.devices.iter().find(|d| d.computer).expect("the computer").clone();
    assert!(!computer.here);
    assert_eq!(phones(&machine), 0, "signing in lets nobody in");
    let computer = computer.id;

    // The server swaps the key.
    let (digits, numbers) = in_the_middle(&first, &machine, &computer).await;
    assert!(!numbers.contains(&spaced(&digits)), "{numbers:?} {digits}");
    assert_eq!(phones(&machine), 0);
    wait("the failed try to end", || first.account().devices.iter().all(|d| !d.here)).await;

    add(&first, &machine, &computer).await;
    wait("the computer to connect", || first.connected()).await;
    assert_eq!(phones(&machine), 1);

    // A new phone: one tap on the old one, and it gets the computer.
    let second = Phone::new(&machine, "second", "Riley's Pixel", Arc::default());
    second.sign_in().await;
    let waiting = second.core.wait_to_be_added(second.seen.clone());
    wait("the new phone on the old one", || {
        first.account().devices.iter().any(|d| d.id == second.id() && d.newer && !d.here)
    })
    .await;
    let letting = first.core.add_phone(second.id(), first.seen.clone());
    let (theirs, ours) = (second.numbers().await, first.numbers().await);
    let same: Vec<&String> = ours.iter().filter(|n| theirs.contains(n)).collect();
    assert_eq!(same.len(), 1, "{ours:?} {theirs:?}");
    letting.pick(same[0].clone());
    waiting.pick(same[0].clone());
    assert!(matches!(first.ended().await, JoinStep::Done { .. }), "{:?}", first.step());
    assert!(matches!(second.ended().await, JoinStep::Done { .. }), "{:?}", second.step());
    wait("the computer on the new phone", || second.connected()).await;
    assert_eq!(phones(&machine), 2);

    // What the server had then, to play it back later.
    wait("the grants", || {
        testing::book().account(EMAIL).grants.iter().any(|g| g.phone == second.id())
    })
    .await;
    let old: Vec<Grant> = testing::book().account(EMAIL).grants.clone();
    let for_second = old.iter().find(|g| g.phone == second.id()).expect("a grant").clone();

    // Signing out and in again keeps the phones that it compared digits with.
    second.core.sign_out().await.expect("signed out");
    second.sign_in().await;
    wait("the old phone again", || {
        second.account().devices.iter().any(|d| d.id == first.id() && d.here)
    })
    .await;

    // Removing the new phone takes it off the account and off the computer.
    first.core.remove_device(second.id()).await.expect("removed");
    wait("the computer to forget the phone", || phones(&machine) == 1).await;
    wait("the phone to hear it", || !second.connected()).await;

    // It comes back, and the server hands it the old approval.
    let (keys, key) = (second.keys.clone(), second.key());
    drop(second);
    let again = Phone::new(&machine, "again", "Riley's Pixel", keys);
    again.sign_in().await;
    testing::book().account(EMAIL).grants.extend(old);
    again.core.refresh_account().await.expect("refreshed");
    drop(again);
    assert!(!shows(&key, &computer, for_second).await, "a removed phone got back in");

    // A stolen mail code: the thief is on the account and signs whatever they like.
    let thief = Phone::new(&machine, "thief", "Thief", Arc::default());
    thief.sign_in().await;
    let (thief_key, thief_id) = (thief.key(), thief.id());
    drop(thief);
    let account = testing::book().account(EMAIL).id.clone();
    let own = grant(&account, &thief_key, &computer, "made-up", now());
    let own = sign_grant(&thief_key, own).expect("signed");
    assert!(!shows(&thief_key, &computer, own.clone()).await, "its own grant");
    // What an approval of the first phone does, so that the refusals below mean something.
    let pairing = {
        let status = ask(&machine, json!({"to": "status"}));
        status["status"]["phones"][0]["id"].as_str().expect("a pairing").to_owned()
    };
    let other = SecretKey::from_bytes(&[9; 32]);
    let fresh = grant(&account, &other, &computer, &pairing, now());
    let fresh = sign_grant(&first.key(), fresh).expect("signed");
    assert!(shows(&other, &computer, fresh.clone()).await, "a fresh approval");
    assert_eq!(phones(&machine), 2);
    let status = ask(&machine, json!({"to": "status"}));
    let listed = status["status"]["phones"].as_array().expect("a list");
    let others = listed.iter().find(|phone| phone["id"] != pairing.as_str()).expect("it");
    machine.remove(others["id"].as_str().expect("a pairing"));
    assert!(!shows(&other, &computer, fresh).await, "after kr remove");
    assert_eq!(phones(&machine), 1);

    // A removal that comes after the approval it takes back: the server held it, or a clock was
    // ahead.
    let late = SecretKey::from_bytes(&[11; 32]);
    let approval = grant(&account, &late, &computer, &pairing, now());
    let approval = sign_grant(&first.key(), approval).expect("signed");
    assert!(shows(&late, &computer, approval.clone()).await, "another approval");
    let removal = Removal {
        account: account.clone(),
        removed: late.public().to_string(),
        made: now() - 20 * 60_000,
        signer: String::new(),
        sig: String::new(),
    };
    let removal = sign_removal(&first.key(), removal).expect("signed");
    testing::book().account(EMAIL).removals.push(removal);
    assert!(!shows(&late, &computer, approval).await, "after its removal");
    assert_eq!(phones(&machine), 1);

    // An approval that the first phone signed, older than a month.
    let month_old = now() - 31 * 24 * 60 * 60_000;
    let stale = grant(&account, &thief_key, &computer, &pairing, month_old);
    let stale = sign_grant(&first.key(), stale).expect("signed");
    assert!(!shows(&thief_key, &computer, stale).await, "an old approval");
    // And a removal of the real phone, which the computer fetches when it next looks.
    let removal = Removal {
        account,
        removed: first.id(),
        made: now(),
        signer: String::new(),
        sig: String::new(),
    };
    let removal = sign_removal(&thief_key, removal).expect("signed");
    testing::book().account(EMAIL).removals.push(removal);
    assert!(!shows(&thief_key, &computer, own).await, "after it asked for removals");
    assert_eq!(phones(&machine), 1, "only the first phone is in");
    assert_ne!(thief_id, first.id());

    // Signing in takes only the mail, so a removal still holds for a phone that our server says
    // signed in again after it. The computer hears of this one from the phone.
    for device in &mut testing::book().account(EMAIL).devices {
        if device.key == thief_id {
            device.added = now() + 20 * 60_000;
        }
    }
    first.core.refresh_account().await.expect("refreshed");
    let removal = Removal {
        account: testing::book().account(EMAIL).id.clone(),
        removed: thief_id.clone(),
        made: now(),
        signer: String::new(),
        sig: String::new(),
    };
    let removal = sign_removal(&first.key(), removal).expect("signed");
    testing::book().account(EMAIL).removals.push(removal);
    first.core.refresh_account().await.expect("refreshed");
    let kept = machine.home.join(".kalareach").join("phones.json");
    wait("the computer to hear of it", || {
        std::fs::read_to_string(&kept).unwrap_or_default().contains(&thief_id)
    })
    .await;

    // A computer that was removed, signed in again and added again stays when the phone signs out
    // and in, though our server still lists the old removal.
    first.core.remove_device(computer.clone()).await.expect("removed");
    wait("the computer to go", || first.seen.cards.lock().unwrap().is_empty()).await;
    sign_in_machine(&machine);
    first.core.refresh_account().await.expect("listed");
    add(&first, &machine, &computer).await;
    wait("the computer again", || first.connected()).await;
    first.core.sign_out().await.expect("signed out");
    first.sign_in().await;
    // Long enough for a computer that is taken off to leave the screen.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(first.connected(), "an old removal took the computer off again");

    // Deleting the account leaves nothing on the server, and the computer stays usable.
    first.core.delete_account().await.expect("deleted");
    assert!(testing::book().accounts.iter().all(|a| a.email != EMAIL));
    wait("signed out", || first.account().email.is_none()).await;
    assert!(first.connected());
}
