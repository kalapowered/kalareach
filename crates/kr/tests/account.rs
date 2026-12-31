// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A real `kr main` and the apps' core on one account, against a relay and a server on this
//! computer. Then the server lies, a sign-in code is stolen, an old approval comes back and a
//! removed phone returns, and none of them gets in. A removal only closes a door, so it holds
//! whoever on the account made it.

#![cfg(unix)]

// Not everything that the other tests need.
#[allow(dead_code)]
mod machine;

use kr_core::*;
use kr_net::iroh::{Endpoint, EndpointId, SecretKey};
use kr_net::{CanGetIn, Code, Frames, JoinError, Listed, Me, address, answer, dial, send};
use kr_net::{show_grant, sign_grant, sign_removal, testing};
use kr_wire::{Door, Event, Grant, Hello, JOIN_ALPN, Join, MAX_JOIN_FRAME, Open, Removal};
use machine::{Machine, SOON, Socket, read, write};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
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
    /// Set when a signed-in card listed no device at all, which shows as having no computer.
    bare: AtomicBool,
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
        if account.email.is_some() && account.devices.is_empty() {
            self.bare.store(true, Ordering::Relaxed);
        }
        *self.account.lock().unwrap() = account;
    }
}

impl PairListener for Seen {
    fn step(&self, _step: PairStep) {}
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
        self.sign_in_as(EMAIL).await;
    }

    async fn sign_in_as(&self, email: &str) {
        self.give_code(email).await;
        // What is on the account comes to the screens by a thread of its own, a moment later.
        let there = |card: AccountCard| card.email.as_deref() == Some(email) && !card.looking;
        wait("the account's list", || there(self.account())).await;
    }

    async fn give_code(&self, email: &str) {
        self.core.send_code(email.into()).await.expect("a code is mailed");
        self.core.sign_in(email.into(), testing::CODE.into()).await.expect("signed in");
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

    /// The number that a new phone shows, once it shows one.
    async fn shown(&self) -> String {
        wait("the number", || matches!(self.step(), Some(JoinStep::Show { .. }))).await;
        let Some(JoinStep::Show { number, .. }) = self.step() else { unreachable!() };
        number
    }

    /// Before the next comparison, so that nothing of the last one is read as its.
    fn forget(&self) {
        *self.seen.step.lock().unwrap() = None;
    }

    /// The numbers to tap on its screen, once it shows them.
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

fn sign_in_machine(machine: &Machine, email: &str) {
    for to in [
        json!({"to": "sign_in", "email": email}),
        json!({"to": "sign_in_code", "email": email, "code": testing::CODE}),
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

/// Waits for `kr pair` to ask for the phone's two digits.
fn asked(socket: &mut Socket) {
    loop {
        let news = read(socket).expect("news from kr pair")["news"].clone();
        if news["news"] == "type" {
            return;
        }
    }
}

/// The two digits that the phone shows once its person tapped the right number.
async fn two(phone: &Phone) -> String {
    wait("the two digits", || matches!(phone.step(), Some(JoinStep::Digits { .. }))).await;
    let Some(JoinStep::Digits { digits, .. }) = phone.step() else { unreachable!() };
    digits
}

/// Why `kr pair` ended without the phone.
fn failed(socket: &mut Socket) -> String {
    loop {
        let news = read(socket).expect("news from kr pair")["news"].clone();
        if news["news"] == "failed" {
            return news["text"].as_str().expect("words").to_owned();
        }
    }
}

/// The right number on the phone, and then `typed` at the computer in place of its two digits.
async fn mistyped(phone: &Phone, machine: &Machine, computer: &str, typed: &str) {
    let mut pair = showing(machine);
    let joining = phone.core.add_computer(computer.into(), phone.seen.clone());
    let digits = digits(&mut pair);
    phone.numbers().await;
    joining.pick(spaced(&digits));
    asked(&mut pair);
    let theirs = two(phone).await;
    let typed = match typed {
        // Two digits that aren't the ones on the phone.
        "other" => format!("{:02}", (theirs.parse::<u32>().expect("digits") + 1) % 100),
        typed if typed == theirs => "no".into(),
        typed => typed.into(),
    };
    write(&mut pair, &json!({"to": "confirm", "digits": typed}));
    let why = failed(&mut pair);
    assert!(why.starts_with("Those aren't the two digits"), "{why}");
    assert!(matches!(phone.ended().await, JoinStep::Failed { .. }), "{:?}", phone.step());
}

/// Whether the computer refuses an app that shows no digits of its own, and what `kr pair` says.
async fn an_old_app(machine: &Machine, computer: &str, account: &str) -> (String, Socket, Code) {
    let (mut pair, code) = machine.show_code();
    let endpoint = endpoint(&SecretKey::generate(), &[]).await;
    let computer: EndpointId = computer.parse().expect("a key");
    let connection = endpoint.connect(address(computer), JOIN_ALPN).await.expect("connects");
    let (mut to, from) = connection.open_bi().await.expect("a stream");
    let (account, name, system) = (account.to_owned(), "Phone".into(), "Linux".into());
    let start = Join::Start { account, name, system, commit: String::new(), check: false };
    kr_net::send(&mut to, &start).await.expect("sent");
    let mut from = kr_net::Frames::new(from);
    let answer = from.next_within::<Join>(MAX_JOIN_FRAME).await;
    assert!(matches!(answer, Ok(Some(Join::No { .. }))), "it went on: {answer:?}");
    let why = loop {
        let news = read(&mut pair).expect("news from kr pair")["news"].clone();
        assert_ne!(news["news"], "failed", "kr pair ended, and its code with it");
        if news["news"] == "note" {
            break news["text"].as_str().expect("words").to_owned();
        }
    };
    endpoint.close().await;
    (why, pair, code)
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
async fn add(phone: &Phone, machine: &Machine, computer: &str) -> Socket {
    let mut pair = showing(machine);
    let email = phone.account().email.expect("signed in");
    let account = testing::book().account(&email).id.clone();
    assert!(turned_away(computer, &"0".repeat(32)).await, "another account");
    let joining = phone.core.add_computer(computer.into(), phone.seen.clone());
    let digits = digits(&mut pair);
    let numbers = phone.numbers().await;
    assert!(numbers.contains(&spaced(&digits)), "{numbers:?} {digits}");
    let mut other = showing(machine);
    assert!(turned_away(computer, &account).await, "a second comparison at once");
    // What is typed in another terminal says nothing about these digits.
    write(&mut other, &json!({"to": "confirm", "digits": "00"}));
    drop(other);
    joining.pick(spaced(&digits));
    asked(&mut pair);
    write(&mut pair, &json!({"to": "confirm", "digits": two(phone).await}));
    assert!(matches!(phone.ended().await, JoinStep::Done { .. }), "{:?}", phone.step());
    pair
}

/// Whether the computer turns away a comparison that names this account.
async fn turned_away(computer: &str, account: &str) -> bool {
    // Its own each time: the tests run side by side, and a relay knows one of a key.
    let key = SecretKey::generate();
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

/// Connects as a paired phone does, and says whether the computer welcomes this key.
async fn welcomed(key: &SecretKey, computer: &str) -> bool {
    let endpoint = endpoint(key, &[]).await;
    let computer: EndpointId = computer.parse().expect("a key");
    let connection = endpoint.connect(address(computer), kr_wire::ALPN).await.expect("connects");
    let answer = async {
        let (mut to, from) = connection.open_bi().await.ok()?;
        let (app, name, system) = ("test".into(), "A phone".into(), "iOS 27.2".into());
        let hello = Hello { wire: kr_wire::WIRE, app, name, system };
        send(&mut to, &Open::Control { hello }).await.ok()?;
        Frames::new(from).next::<Event>().await.ok()?
    };
    let answer = tokio::time::timeout(SOON, answer).await.expect("an answer, or the door shut");
    endpoint.close().await;
    matches!(answer, Some(Event::Welcome { .. }))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_removed_while_its_computer_could_not_ask_gets_nothing() {
    const WHO: &str = "kim@example.com";
    let mut machine = Machine::start();
    sign_in_machine(&machine, WHO);
    let lost = Phone::new(&machine, "lost", "Kim's iPhone", Arc::default());
    lost.sign_in_as(WHO).await;
    let computer = lost.account().devices.iter().find(|d| d.computer).expect("it").clone();
    add(&lost, &machine, &computer.id).await;
    wait("the computer to connect", || lost.connected()).await;
    let new = Phone::new(&machine, "new", "Kim's Pixel", Arc::default());
    new.sign_in_as(WHO).await;
    add(&new, &machine, &computer.id).await;
    let (lost_key, signer) = (lost.key(), new.key());
    let account = testing::book().account(WHO).id.clone();
    let door = Door { computer: computer.id.clone(), pairing: pairing(&machine, "Kim's iPhone") };
    let gone = removal(&account, lost.id(), now(), &signer);
    drop(lost);
    drop(new);
    assert!(welcomed(&lost_key, &computer.id).await, "before its removal");

    // Our server doesn't answer while the computer starts. The removal arrives there meanwhile,
    // and the phone comes before the computer asks again of its own accord.
    testing::book().account(WHO).down = true;
    machine.restart();
    wait("a look that fails", || testing::book().account(WHO).refused > 0).await;
    {
        let mut book = testing::book();
        let listed = book.account(WHO);
        listed.removals.push(naming(gone, vec![door]));
        listed.down = false;
    }
    assert!(!welcomed(&lost_key, &computer.id).await, "after its removal");
    assert_eq!(phones(&machine), 1);
}

/// A removal as a phone on the account signs it.
fn removal(account: &str, removed: String, made: u64, signer: &SecretKey) -> Removal {
    let account = account.to_owned();
    let (signer_key, sig) = (String::new(), String::new());
    let removal = Removal {
        account,
        removed,
        made,
        signer: signer_key,
        sig,
        at: None,
        by: None,
        earlier: Vec::new(),
    };
    sign_removal(signer, removal).expect("signed")
}

/// The pairings that a removal takes. The signature doesn't cover them.
fn naming(removal: Removal, doors: Vec<Door>) -> Removal {
    Removal { at: Some(doors), ..removal }
}

/// Waits for something that the phone only sees by looking at the account.
async fn looked(what: &str, phone: &Phone, mut until: impl FnMut(AccountCard) -> bool) {
    let started = Instant::now();
    while !until(phone.account()) {
        assert!(started.elapsed() < SOON, "waited too long for {what}: {:?}", phone.account());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let _ = phone.core.refresh_account().await;
    }
}

/// Waits until the computers that a device gets into are these.
async fn gets_into(what: &str, phone: &Phone, device: &str, computers: &[&str]) {
    looked(what, phone, |card| {
        card.devices.iter().any(|d| d.id == device && d.gets_into == computers)
    })
    .await;
}

/// The pairing that the computer has for the phone of this name.
fn pairing(machine: &Machine, name: &str) -> String {
    let status = ask(machine, json!({"to": "status"}));
    let phones = status["status"]["phones"].as_array().expect("a list");
    let found = phones.iter().find(|phone| phone["name"] == name).expect("that phone");
    found["id"].as_str().expect("a pairing").to_owned()
}

/// Waits until the account has the computer's word for the pairing that the phone has now.
async fn told(owner: &str, machine: &Machine, computer: &str, phone: &str, name: &str) {
    let pairing = pairing(machine, name);
    wait("the computer to tell the account", || {
        let mut book = testing::book();
        let devices = &book.account(owner).devices;
        let computer = devices.iter().find(|d| d.key == computer);
        let mut listed = computer.and_then(|c| c.phones.as_ref()).into_iter().flatten();
        listed.any(|one| one.phone == phone && one.pairing == pairing)
    })
    .await;
}

/// Waits until the computer has acted on a removal of this key.
async fn barred(machine: &Machine, key: &str) {
    let kept = machine.home.join(".kalareach").join("phones.json");
    wait("the computer to look", || {
        std::fs::read_to_string(&kept).unwrap_or_default().contains(key)
    })
    .await;
}

/// What `kr pair` says once the phone is in.
fn paired(pair: &mut Socket) -> Value {
    loop {
        let news = read(pair).expect("news from kr pair")["news"].clone();
        if news["news"] == "paired" {
            return news;
        }
    }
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
    // The person sees neither of the other screen's numbers, so they stop kr pair.
    drop(pair);
    joining.stop();
    theirs.close().await;
    testing::book().account(EMAIL).devices.retain(|d| d.key != fake_id);
    (digits, numbers)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_lets_devices_find_each_other_and_a_server_that_lies_gets_nobody_in() {
    let machine = Machine::start();
    sign_in_machine(&machine, EMAIL);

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

    // A yes typed by habit lets nobody in, and nor do other digits. There is one try.
    for typed in ["y", "", "100", "other"] {
        mistyped(&first, &machine, &computer, typed).await;
        assert_eq!(phones(&machine), 0, "{typed:?} let the phone in");
    }
    let account = testing::book().account(EMAIL).id.clone();
    let (why, ..) = an_old_app(&machine, &computer, &account).await;
    assert!(why.contains("too old"), "{why}");
    assert_eq!(phones(&machine), 0);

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
    // Somebody else's removal of its key, from just before the two compare digits, doesn't undo
    // that afterwards.
    let stranger = SecretKey::from_bytes(&[31; 32]);
    let account = testing::book().account(EMAIL).id.clone();
    let theirs = removal(&account, second.id(), now(), &stranger);
    testing::book().account(EMAIL).removals.push(theirs);
    first.core.refresh_account().await.expect("refreshed");
    let letting = first.core.add_phone(second.id(), first.seen.clone());
    let (shown, numbers) = (second.shown().await, first.numbers().await);
    assert_eq!(numbers.len(), 6, "{numbers:?}");
    assert!(numbers.contains(&shown), "{numbers:?} {shown}");
    letting.pick(shown);
    assert!(matches!(first.ended().await, JoinStep::Done { .. }), "{:?}", first.step());
    assert!(matches!(second.ended().await, JoinStep::Done { .. }), "{:?}", second.step());
    drop(waiting);
    second.core.confirm_let_in();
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

    // An app of before names no pairings, and a computer takes nothing from the account on the
    // word of a phone that isn't in it. Another phone that is in brings such a removal itself.
    let spare = SecretKey::from_bytes(&[25; 32]);
    let approved = pairing(&machine, "Riley's iPhone");
    let approval = grant(&account, &spare, &computer, &approved, now());
    let approval = sign_grant(&first.key(), approval).expect("signed");
    assert!(shows(&spare, &computer, approval).await, "approved");
    second.core.remove_machine(computer.clone()).await.expect("left");
    wait("the computer to forget it", || phones(&machine) == 2).await;
    let gone = removal(&account, spare.public().to_string(), now(), &second.key());
    testing::book().account(EMAIL).removals.push(gone);
    first.core.refresh_account().await.expect("refreshed");
    wait("the computer to be told", || phones(&machine) == 1).await;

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
    let before = now() - 20 * 60_000;
    let taken_back = removal(&account, late.public().to_string(), before, &first.key());
    testing::book().account(EMAIL).removals.push(taken_back);
    assert!(!shows(&late, &computer, approval).await, "after its removal");
    assert_eq!(phones(&machine), 1);

    // An approval that the first phone signed, older than a month.
    let month_old = now() - 31 * 24 * 60 * 60_000;
    let stale = grant(&account, &thief_key, &computer, &pairing, month_old);
    let stale = sign_grant(&first.key(), stale).expect("signed");
    assert!(!shows(&thief_key, &computer, stale).await, "an old approval");
    // A removal needs no trust, because it lets nobody in: the thief's takes out a phone that came
    // in on an approval.
    let spare = SecretKey::from_bytes(&[13; 32]);
    let approval = grant(&account, &spare, &computer, &pairing, now());
    let approval = sign_grant(&first.key(), approval).expect("signed");
    assert!(shows(&spare, &computer, approval.clone()).await, "a third approval");
    let thiefs = removal(&account, spare.public().to_string(), now(), &thief_key);
    testing::book().account(EMAIL).removals.push(naming(thiefs, Vec::new()));
    assert!(!shows(&spare, &computer, approval).await, "after the thief removed it");
    assert!(!shows(&thief_key, &computer, own).await, "its own grant, still");
    assert_eq!(phones(&machine), 1, "only the first phone is in");

    // Signing in takes only the mail, so a removal still holds for a phone that our server says
    // signed in again after it. The computer hears of this one from the phone.
    for device in &mut testing::book().account(EMAIL).devices {
        if device.key == thief_id {
            device.added = now() + 20 * 60_000;
        }
    }
    first.core.refresh_account().await.expect("refreshed");
    let thiefs = removal(&account, thief_id.clone(), now(), &first.key());
    testing::book().account(EMAIL).removals.push(thiefs);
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
    sign_in_machine(&machine, EMAIL);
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

/// The new phone waits and the old one taps, and returns what the old one then shows.
async fn asks(new: &Phone, old: &Phone) -> (Arc<Joining>, Arc<Joining>, String, Vec<String>) {
    new.forget();
    old.forget();
    let waiting = new.core.wait_to_be_added(new.seen.clone());
    looked("the new phone on the old one", old, |card| {
        card.devices.iter().any(|d| d.id == new.id() && d.newer && !d.here)
    })
    .await;
    let letting = old.core.add_phone(new.id(), old.seen.clone());
    let shown = new.shown().await;
    let numbers = old.numbers().await;
    (waiting, letting, shown, numbers)
}

/// Why a comparison failed, and whether the screen offers to try again.
async fn refused(phone: &Phone) -> (String, bool) {
    match phone.ended().await {
        JoinStep::Failed { text, again } => (text, again),
        step => panic!("it didn't fail: {step:?}"),
    }
}

/// One right tap on the phone that is in lets a new one in, and nothing else does. The new phone
/// takes nothing before its person says Done, since it can't tell whose phone let it in.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_phone_takes_nothing_before_done_and_one_wrong_number_ends_it() {
    const OWNER: &str = "nina@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    let old = Phone::new(&machine, "old", "Nina's iPhone", Arc::default());
    old.sign_in_as(OWNER).await;
    looked("the computer", &old, |card| card.devices.iter().any(|d| d.computer)).await;
    let computer = old.account().devices.iter().find(|d| d.computer).expect("it").id.clone();
    add(&old, &machine, &computer).await;
    let new = Phone::new(&machine, "new", "Nina's iPad", Arc::default());
    new.sign_in_as(OWNER).await;

    // A phone that signed in after it isn't answered, whatever it calls itself.
    let later = Phone::new(&machine, "later", "Nina's iPhone", Arc::default());
    later.sign_in_as(OWNER).await;
    new.forget();
    let waiting = new.core.wait_to_be_added(new.seen.clone());
    looked("the new phone on the later one", &later, |card| {
        card.devices.iter().any(|d| d.id == new.id())
    })
    .await;
    let _dialling = later.core.add_phone(new.id(), later.seen.clone());
    let (why, _) = refused(&later).await;
    assert!(why.starts_with("On Nina's iPad, open KalaReach"), "{why}");
    assert_eq!(new.account().let_in, None);
    drop(waiting);

    // Not me: nothing happens, and the new phone hears it.
    let (_waiting, letting, _, _) = asks(&new, &old).await;
    letting.not_me();
    let (why, again) = refused(&old).await;
    assert!(why.starts_with("Nothing was let in.") && !again, "{why}");
    let (why, again) = refused(&new).await;
    assert!(why.contains("said no") && !again, "{why}");
    assert_eq!(new.account().let_in, None);

    // The right number. The app is closed before Done: nothing has been taken, and the screen that
    // asks is there again when it opens.
    let (waiting, letting, shown, _) = asks(&new, &old).await;
    letting.pick(shown);
    assert!(matches!(old.ended().await, JoinStep::Done { .. }), "{:?}", old.step());
    assert!(matches!(new.ended().await, JoinStep::Done { .. }), "{:?}", new.step());
    drop(waiting);
    let keys = new.keys.clone();
    drop(new);
    let new = Phone::new(&machine, "new", "Nina's iPad", keys);
    looked("the closing screen", &new, |card| card.let_in.as_deref() == Some("Nina's iPhone"))
        .await;
    // The old phone has left its grants on the server by now, and they wait there too.
    wait("the grants", || {
        testing::book().account(OWNER).grants.iter().any(|g| g.phone == new.id())
    })
    .await;
    new.core.refresh_account().await.expect("refreshed");
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!new.connected(), "a computer was taken before Done");
    assert_eq!(phones(&machine), 1, "the new phone got in before Done");

    // That wasn't me, while our server can't be told: what came is gone at once, and the account
    // is told as soon as it can be. Then every device is signed out.
    testing::book().account(OWNER).down = true;
    new.core.reject_let_in().await.expect_err("our server is down");
    looked("that it is on its way", &new, |card| {
        card.signing_out && card.let_in.is_none() && card.devices.is_empty()
    })
    .await;
    testing::book().account(OWNER).down = false;
    new.core.refresh_account().await.expect("signed out");
    wait("signed out here", || new.account().email.is_none()).await;
    assert!(!new.account().signing_out);
    assert!(!new.connected(), "a computer was taken after That wasn't me");
    old.core.refresh_account().await.expect("looked");
    wait("signed out there", || old.account().email.is_none()).await;
    assert!(testing::book().account(OWNER).devices.is_empty());
    assert_eq!(phones(&machine), 1, "what was paired stays paired");

    // The other phone took this one off first: That wasn't me can't promise that it went too.
    old.sign_in_as(OWNER).await;
    new.sign_in_as(OWNER).await;
    let (_waiting, letting, shown, _) = asks(&new, &old).await;
    letting.pick(shown);
    assert!(matches!(new.ended().await, JoinStep::Done { .. }), "{:?}", new.step());
    old.core.remove_device(new.id()).await.expect("removed");
    let why = new.core.reject_let_in().await.expect_err("signed out before");
    assert!(format!("{why:?}").contains("already been signed out"), "{why:?}");
    wait("signed out", || new.account().email.is_none()).await;
    assert_eq!(new.account().let_in, None);
    new.core.dismiss_warning();
    wait("the warning put away", || new.account().warning.is_none()).await;

    // The same while it was still on its way: nobody is looking when that is found out, so it
    // stays on the account page until it is put away, also over a restart of the app.
    old.sign_in_as(OWNER).await;
    new.sign_in_as(OWNER).await;
    let (_waiting, letting, shown, _) = asks(&new, &old).await;
    letting.pick(shown);
    assert!(matches!(new.ended().await, JoinStep::Done { .. }), "{:?}", new.step());
    testing::book().account(OWNER).down = true;
    new.core.reject_let_in().await.expect_err("our server is down");
    testing::book().account(OWNER).devices.retain(|device| device.key != new.id());
    testing::book().account(OWNER).down = false;
    let _ = new.core.refresh_account().await;
    wait("signed out", || new.account().email.is_none()).await;
    let keys = new.keys.clone();
    drop(new);
    let new = Phone::new(&machine, "new", "Nina's iPad", keys);
    looked("that it is said", &new, |card| card.warning.is_some()).await;
    let warning = new.account().warning.expect("said");
    assert!(warning.contains("may still be signed in"), "{warning}");
    new.core.dismiss_warning();
    wait("the warning put away", || new.account().warning.is_none()).await;
    old.core.remove_device(new.id()).await.expect("removed");

    // A wrong number ends the request, and no next one can be made for a while.
    new.sign_in_as(OWNER).await;
    let (_waiting, letting, shown, numbers) = asks(&new, &old).await;
    let wrong = numbers.into_iter().find(|number| *number != shown).expect("five of them");
    letting.pick(wrong);
    let (why, again) = refused(&old).await;
    assert!(why.starts_with("That wasn't the number") && !again, "{why}");
    let (why, again) = refused(&new).await;
    assert!(why.starts_with("Your other phone says: That wasn't the number") && !again, "{why}");
    looked("it held back", &old, |card| {
        card.devices.iter().any(|d| d.id == new.id() && d.held_back)
    })
    .await;
    old.forget();
    let _letting = old.core.add_phone(new.id(), old.seen.clone());
    let (why, again) = refused(&old).await;
    assert!(why.starts_with("A wrong number") && !again, "{why}");
    assert_eq!(new.account().let_in, None);
    assert_eq!(phones(&machine), 1);
}

/// A lost phone and a new one, both paired with the computer by a code and signed in on an
/// account that the computer is not on: only the new phone can tell it of a removal.
async fn lost_and_new(machine: &Machine, owner: &str) -> (Phone, Phone) {
    let lost = Phone::new(machine, "lost", "Lost iPhone", Arc::default());
    let new = Phone::new(machine, "new", "New Pixel", Arc::default());
    for phone in [&lost, &new] {
        let (_pair, code) = machine.show_code();
        phone.core.pair(code.link(), phone.seen.clone()).await.expect("paired");
        phone.sign_in_as(owner).await;
    }
    let both = |card: AccountCard| card.devices.iter().any(|d| d.id == lost.id());
    looked("the lost phone on the account", &new, both).await;
    (lost, new)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_was_paired_again_is_said_to_the_one_that_removed_it() {
    const OWNER: &str = "uma@example.com";
    let mut machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    let (lost, new) = lost_and_new(&machine, OWNER).await;
    // The removal is to name the pairing, and our server is down, so that only the phone brings it.
    let devices = new.account().devices;
    let computer = devices.iter().find(|d| d.computer).expect("the computer").name.clone();
    gets_into("the pairing to be known", &new, &lost.id(), &[computer.as_str()]).await;
    machine.turn_off();
    testing::book().account(OWNER).down = true;
    new.core.remove_device(lost.id()).await.expect("removed");
    let is = |how| new.account().waiting.iter().any(|left| left.how == how);
    wait("the computer to be off", || is(HowCut::Off)).await;

    // The phone is paired again before the one that removed it gets through. Its app was closed
    // meanwhile: an open one still tries the port that the computer had, and here another test's
    // computer may have that by now.
    new.core.active(false);
    let keys = lost.keys.clone();
    drop(lost);
    let lost = Phone::new(&machine, "lost", "Lost iPhone", keys);
    machine.turn_on();
    let (_pair, code) = machine.show_code();
    lost.core.pair(code.link(), lost.seen.clone()).await.expect("paired again");
    new.core.active(true);

    wait("to be told", || is(HowCut::Again)).await;
    let waiting = new.account().waiting;
    assert!(matches!(&waiting[..], [left] if left.phone == "Lost iPhone"), "{waiting:?}");
    assert_eq!(phones(&machine), 2);
}

/// Three phones, each paired by a code with a computer that is not on their account. The first one
/// has let the last one in.
async fn three_phones(machine: &Machine, owner: &str) -> (Phone, Phone, Phone) {
    let phone = |folder, name| Phone::new(machine, folder, name, Arc::default());
    let (first, lost) = (phone("first", "Kim's iPhone"), phone("lost", "Kim's iPad"));
    let new = phone("new", "Kim's Pixel");
    for phone in [&first, &lost, &new] {
        let (_pair, code) = machine.show_code();
        phone.core.pair(code.link(), phone.seen.clone()).await.expect("paired");
        phone.sign_in_as(owner).await;
    }
    let (_waiting, joining, number, _) = asks(&new, &first).await;
    joining.pick(number);
    assert!(matches!(first.ended().await, JoinStep::Done { .. }), "{:?}", first.step());
    new.core.confirm_let_in();
    assert_eq!(phones(machine), 3);
    (first, lost, new)
}

/// A computer takes nothing that a phone signed before it was removed there itself. So what this
/// phone passes on has to come in the order that it was made in, also when the first try fails.
#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_was_off_hears_of_removals_in_their_order() {
    const OWNER: &str = "kim@example.com";
    let mut machine = Machine::start();
    let (first, lost, new) = three_phones(&machine, OWNER).await;

    machine.turn_off();
    first.core.remove_device(lost.id()).await.expect("removed");
    looked("the removal on the new phone", &new, |card| !card.waiting.is_empty()).await;
    let gone = first.id();
    drop(first);
    new.core.remove_device(gone).await.expect("removed");
    // Until every try so far is over, or all but the last removal.
    tokio::time::sleep(std::time::Duration::from_secs(11)).await;
    assert_eq!(new.account().waiting.len(), 2, "{:?}", new.account());
    machine.turn_on();
    wait("both to be out", || new.account().waiting.is_empty() && phones(&machine) == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_was_let_back_in_is_not_named_for_a_computer_that_is_added_later() {
    const OWNER: &str = "lea@example.com";
    let (mut machine, later) = (Machine::start(), Machine::start());
    let (lost, new) = lost_and_new(&machine, OWNER).await;
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off", || phones(&machine) == 1).await;
    // It is found again half an hour later, and let in with the digits. Only the phone's own file
    // says so here: whoever else has the removal says when it was really made.
    machine.turn_off();
    let keys = new.keys.clone();
    drop(new);
    let file = machine.home.join("new").join("account.json");
    let mut kept: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let made = &mut kept["removals"][0]["removal"]["made"];
    *made = json!(made.as_u64().expect("a time") - 30 * 60_000);
    std::fs::write(&file, kept.to_string()).unwrap();
    testing::book().account(OWNER).removals.clear();
    let new = Phone::new(&machine, "new", "New Pixel", keys);
    lost.sign_in_as(OWNER).await;
    let (_waiting, joining, number, _) = asks(&lost, &new).await;
    joining.pick(number);
    assert!(matches!(new.ended().await, JoinStep::Done { .. }), "{:?}", new.step());
    lost.core.confirm_let_in();

    // Both are paired with another computer, the one that was away first.
    for phone in [&lost, &new] {
        let (_pair, code) = later.show_code();
        phone.core.pair(code.link(), phone.seen.clone()).await.expect("paired");
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(new.account().waiting, vec![], "it is in on purpose");
    assert_eq!(phones(&later), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_calls_a_removed_phone_a_computer_does_not_hide_it() {
    const OWNER: &str = "pat@example.com";
    let machine = Machine::start();
    let (lost, new) = lost_and_new(&machine, OWNER).await;
    for device in &mut testing::book().account(OWNER).devices {
        if device.key == lost.id() {
            device.kind = "machine".into();
        }
    }
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off", || phones(&machine) == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn kr_pair_keeps_its_code_for_an_app_that_is_too_old_to_be_added() {
    const OWNER: &str = "ike@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    let phone = Phone::new(&machine, "phone", "Max's iPhone", Arc::default());
    phone.sign_in_as(OWNER).await;
    looked("the computer", &phone, |card| card.devices.iter().any(|d| d.computer)).await;
    let computer = phone.account().devices.iter().find(|d| d.computer).expect("it").id.clone();
    let account = testing::book().account(OWNER).id.clone();

    let (why, mut pair, code) = an_old_app(&machine, &computer, &account).await;
    assert!(why.contains("too old"), "{why}");
    assert!(why.lines().all(|line| line.len() <= 78), "{why}");
    phone.core.pair(code.link(), phone.seen.clone()).await.expect("the code still works");
    paired(&mut pair);
    assert_eq!(phones(&machine), 1);

    // Somebody who knows the account starts to compare and goes before any digits.
    let (mut pair, code) = machine.show_code();
    let endpoint = endpoint(&SecretKey::generate(), &[]).await;
    let to: EndpointId = computer.parse().expect("a key");
    let connection = endpoint.connect(address(to), JOIN_ALPN).await.expect("connected");
    let (mut to, _from) = connection.open_bi().await.expect("a stream");
    let (name, system) = ("Phone".into(), "Linux".into());
    let start = Join::Start { account, name, system, commit: String::new(), check: true };
    kr_net::send(&mut to, &start).await.expect("sent");
    // Its answer is on the way: then it leaves.
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    endpoint.close().await;
    let said = loop {
        let news = read(&mut pair).expect("news from kr pair")["news"].clone();
        assert_ne!(news["news"], "failed", "kr pair was ended: {news}");
        if news["news"] == "note" {
            break news["text"].as_str().expect("words").to_owned();
        }
    };
    assert!(said.contains("stopped before any digits"), "{said}");
    assert!(said.lines().all(|line| line.len() <= 78), "{said}");
    let other = Phone::new(&machine, "other", "Max's Pixel", Arc::default());
    other.core.pair(code.link(), other.seen.clone()).await.expect("the code still works");
    paired(&mut pair);
    assert_eq!(phones(&machine), 2);
}

/// A phone is removed from another one while the computer is off and hasn't said who is in it, as
/// one with the last release hadn't. It isn't taken for told while it lists the lost phone, and it
/// cuts it off when it comes on. `in_it` is whether the phone that removes is in the computer.
async fn removed_before_the_computer_said_who_is_in_it(owner: &str, in_it: bool) {
    let mut machine = Machine::start();
    sign_in_machine(&machine, owner);
    let lost = Phone::new(&machine, "lost", "Lost iPhone", Arc::default());
    let new = Phone::new(&machine, "new", "New Pixel", Arc::default());
    for (phone, pairs) in [(&lost, true), (&new, in_it)] {
        if pairs {
            let (_pair, code) = machine.show_code();
            phone.core.pair(code.link(), phone.seen.clone()).await.expect("paired");
        }
        phone.sign_in_as(owner).await;
    }
    looked("both on the account", &new, |card| card.devices.iter().any(|d| d.id == lost.id()))
        .await;
    let computer = new.account().devices.iter().find(|d| d.computer).expect("it").clone();
    told(owner, &machine, &computer.id, &lost.id(), "Lost iPhone").await;

    machine.turn_off();
    let says = |phones: Option<Vec<CanGetIn>>| {
        let mut book = testing::book();
        let devices = &mut book.account(owner).devices;
        let listed = devices.iter_mut().find(|d| d.key == computer.id).expect("listed");
        std::mem::replace(&mut listed.phones, phones)
    };
    let said = says(None);
    looked("the list without it", &new, |card| {
        // What the computer said last may come in only now.
        says(None);
        card.devices.iter().any(|d| d.id == lost.id() && d.gets_into.is_empty())
    })
    .await;
    new.core.remove_device(lost.id()).await.expect("removed");
    // Its word comes before it has acted on the removal.
    says(said);
    new.core.refresh_account().await.expect("looked");
    let waiting = new.account().waiting;
    assert!(waiting.iter().any(|left| left.computer == computer.name), "taken for told");

    machine.turn_on();
    wait("the lost phone to be cut off", || phones(&machine) == usize::from(in_it)).await;
    looked("nothing left to say", &new, |card| {
        card.waiting.is_empty() && card.devices.iter().all(|d| d.id != lost.id())
    })
    .await;
    if !in_it {
        return;
    }

    // The times decide where no pairing is named, so one that was made since stays.
    let account = testing::book().account(owner).id.clone();
    let third = SecretKey::from_bytes(&[31; 32]);
    let old = removal(&account, new.id(), now() - 60 * 60_000, &third);
    testing::book().account(owner).removals.push(naming(old, Vec::new()));
    let marker = SecretKey::from_bytes(&[33; 32]).public().to_string();
    let seen = naming(removal(&account, marker.clone(), now(), &third), Vec::new());
    testing::book().account(owner).removals.push(seen);
    machine.restart();
    barred(&machine, &marker).await;
    assert_eq!(phones(&machine), 1, "a removal from before the pairing took it");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_had_not_said_who_is_in_it_cuts_the_lost_phone_off() {
    removed_before_the_computer_said_who_is_in_it("lee@example.com", true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn it_does_also_when_the_phone_that_removes_is_not_in_it() {
    removed_before_the_computer_said_who_is_in_it("noor@example.com", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_computer_that_was_never_added_asks_nothing_of_the_person() {
    const OWNER: &str = "ash@example.com";
    let machine = Machine::start();
    let phone = Phone::new(&machine, "phone", "Ash's iPhone", Arc::default());
    phone.sign_in_as(OWNER).await;
    // Two computers on the account that don't say who can get into them.
    let old = SecretKey::from_bytes(&[41; 32]).public().to_string();
    for (key, name) in
        [(old.clone(), "Old Mac"), (SecretKey::generate().public().to_string(), "PC")]
    {
        let (kind, name, added) = ("machine".to_owned(), name.to_owned(), now());
        let listed = Listed { key, kind, name, added, phones: None };
        testing::book().account(OWNER).devices.push(listed);
    }
    looked("both computers", &phone, |card| {
        card.devices.iter().filter(|d| d.computer).count() == 2
    })
    .await;
    phone.core.remove_device(old.clone()).await.expect("removed");
    looked("it to be gone", &phone, |card| card.devices.iter().all(|d| d.id != old)).await;
    let waiting = phone.account().waiting;
    assert!(waiting.is_empty(), "{waiting:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_reaches_the_computers_while_our_server_is_down() {
    const OWNER: &str = "alex@example.com";
    let machine = Machine::start();
    let (lost, new) = lost_and_new(&machine, OWNER).await;
    testing::book().account(OWNER).down = true;
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off", || phones(&machine) == 1).await;
    assert!(new.account().devices.iter().all(|d| d.id != lost.id()));
    assert!(testing::book().account(OWNER).removals.is_empty());
    testing::book().account(OWNER).down = false;
    looked("our server to hear of it", &new, |card| {
        let told = testing::book().account(OWNER).removals.iter().any(|r| r.removed == lost.id());
        told && card.devices.iter().all(|d| d.id != lost.id())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_the_phone_could_not_save_is_said_and_saved_later() {
    const OWNER: &str = "jo@example.com";
    let machine = Machine::start();
    let (lost, new) = lost_and_new(&machine, OWNER).await;
    // No look writes the file then, so only trying again can.
    testing::book().account(OWNER).down = true;
    let folder = machine.home.join("new");
    // Nothing can be written where the new copy goes.
    std::fs::create_dir(folder.join("account.new")).expect("in the way");
    new.core.remove_device(lost.id()).await.expect_err("said that it wasn't saved");
    let saved = || {
        let file = std::fs::read(folder.join("account.json")).expect("the account file");
        let kept: Value = serde_json::from_slice(&file).expect("what it says");
        kept["removed"].as_array().is_some_and(|keys| keys.iter().any(|key| *key == lost.id()))
    };
    assert!(!saved());
    std::fs::remove_dir(folder.join("account.new")).expect("out of the way");
    new.core.active(false);
    new.core.active(true);
    wait("it to be saved", saved).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_did_not_come_is_not_shown_as_no_computers() {
    const OWNER: &str = "max@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    // The code is taken and the first look for the list fails.
    testing::book().account(OWNER).down = true;
    let phone = Phone::new(&machine, "phone", "iPhone", Arc::default());
    phone.give_code(OWNER).await;
    wait("signed in", || phone.account().email.is_some()).await;
    assert!(phone.account().looking, "{:?}", phone.account());
    testing::book().account(OWNER).down = false;
    looked("the list", &phone, |card| !card.looking && card.devices.iter().any(|d| d.computer))
        .await;
}

/// What `kr status` prints.
fn status_text(machine: &Machine) -> String {
    let said = machine::kr(&machine.home).arg("status").output().expect("kr status");
    String::from_utf8_lossy(&said.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_removed_on_the_account_is_cut_off_and_cannot_undo_it() {
    const OWNER: &str = "sam@example.com";
    let mut machine = Machine::start();
    sign_in_machine(&machine, OWNER);

    let lost = Phone::new(&machine, "lost", "Sam's iPhone", Arc::default());
    lost.sign_in_as(OWNER).await;
    let computer = lost.account().devices.iter().find(|d| d.computer).expect("it").clone();
    assert!(!lost.seen.bare.load(Ordering::Relaxed), "shown signed in before the list was there");
    add(&lost, &machine, &computer.id).await;
    wait("the computer to connect", || lost.connected()).await;

    // The computer tells the account who can get into it. The new phone, which never got into the
    // computer itself, sees it there and removes the lost one. The computer is asked to look,
    // rather than finding out minutes later.
    let new = Phone::new(&machine, "new", "Sam's Pixel", Arc::default());
    new.sign_in_as(OWNER).await;
    let at_it = [computer.name.as_str()];
    gets_into("the lost phone on the computer", &new, &lost.id(), &at_it).await;
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off", || !lost.connected()).await;
    assert_eq!(phones(&machine), 0);
    wait("nothing left to wait for", || new.account().waiting.is_empty()).await;
    let said = "Sam's iPhone was removed from your account just now. \
                If that wasn't you, type kr sign-out.";
    assert!(status_text(&machine).contains(said), "{}", status_text(&machine));
    let account = testing::book().account(OWNER).id.clone();
    let first_pairing = testing::book().account(OWNER).removals[0].at.clone().expect("named");
    assert_eq!(first_pairing.len(), 1);

    // With no phone in, the computer still listens for those of the account.
    let mut pair = add(&new, &machine, &computer.id).await;
    let news = paired(&mut pair);
    assert_eq!((&news["removed"], &news["back"]), (&json!([]), &json!(false)));
    wait("the computer on the new phone", || new.connected()).await;

    // The lost phone signs in again with a code from the mail on it, and removes the new one. That
    // takes the new phone off the account, and not off the computer.
    let keys = lost.keys.clone();
    drop(lost);
    let lost = Phone::new(&machine, "lost", "Sam's iPhone", keys);
    lost.sign_in_as(OWNER).await;
    gets_into("the new phone on the computer", &lost, &new.id(), &at_it).await;
    lost.core.remove_device(new.id()).await.expect("the account takes it");
    // A removal that the computer takes, made after it, shows that it saw both.
    let third = SecretKey::from_bytes(&[17; 32]);
    let marker = SecretKey::from_bytes(&[15; 32]).public().to_string();
    let seen = naming(removal(&account, marker.clone(), now(), &third), Vec::new());
    testing::book().account(OWNER).removals.push(seen);
    machine.restart();
    barred(&machine, &marker).await;
    assert_eq!(phones(&machine), 1, "the new phone is still in");

    // The lost phone turns up, and a person at the computer lets it in again. `kr pair` says what
    // had happened. What was signed on it while it was lost names the pairing from before, and
    // counts for nothing when it is sent now.
    let mut pair = add(&lost, &machine, &computer.id).await;
    assert_eq!(paired(&mut pair)["back"], json!(true));
    // The computer didn't take it, and the app says so: nothing else is waited for.
    let settled = |card: AccountCard| card.waiting.iter().all(|left| left.how == HowCut::Again);
    looked("the queued removal to arrive", &lost, settled).await;
    assert_eq!(phones(&machine), 2);
    assert!(!status_text(&machine).contains("was removed"), "{}", status_text(&machine));

    // The same, as a phone signs it that still has its old pairing here: it names that one, and
    // is refused, though the phone is in again.
    let door = Door { computer: computer.id.clone(), pairing: pairing(&machine, "Sam's Pixel") };
    let mut queued = naming(removal(&account, new.id(), now(), &lost.key()), vec![door]);
    queued.by = Some(first_pairing.clone());
    machine.turn_off();
    testing::book().account(OWNER).removals.push(queued);
    // The app that signed it no longer knows it, as after it was installed again. It brings it to
    // the computer, which can't look at the account itself.
    lost.core.refresh_account().await.expect("looked");
    testing::book().account(OWNER).down = true;
    machine.turn_on();
    looked("the lost phone to have brought it", &lost, settled).await;
    assert_eq!(phones(&machine), 2, "a removal from before the new pairing was brought again");
    testing::book().account(OWNER).down = false;
    let marker = SecretKey::from_bytes(&[23; 32]).public().to_string();
    let seen = naming(removal(&account, marker.clone(), now(), &third), Vec::new());
    testing::book().account(OWNER).removals.push(seen);
    machine.restart();
    barred(&machine, &marker).await;
    assert_eq!(phones(&machine), 2, "a removal from before the new pairing counted");

    // No clock is asked: a removal that names the pairing from before takes nothing away, also
    // one that says it was made tomorrow.
    let tomorrow = now() + 24 * 60 * 60_000;
    let huge = SecretKey::from_bytes(&[27; 32]).public().to_string();
    let endless = Door { computer: computer.id.clone(), pairing: "x".repeat(20_000) };
    let made_up = naming(removal(&account, huge.clone(), now(), &third), vec![endless]);
    testing::book().account(OWNER).removals.push(made_up);
    let stale = removal(&account, lost.id(), tomorrow, &third);
    testing::book().account(OWNER).removals.push(naming(stale, first_pairing));
    let marker = SecretKey::from_bytes(&[19; 32]).public().to_string();
    let seen = naming(removal(&account, marker.clone(), now(), &third), Vec::new());
    testing::book().account(OWNER).removals.push(seen);
    machine.restart();
    barred(&machine, &marker).await;
    assert_eq!(phones(&machine), 2, "the old removal took the new pairing");
    let kept = std::fs::read_to_string(machine.home.join(".kalareach").join("phones.json"));
    assert!(!kept.expect("a list").contains(&huge), "a removal of any size was kept");

    // A key that the computer doesn't know is barred too: a lost phone may hold an approval for
    // it that is still good.
    let spare = SecretKey::from_bytes(&[21; 32]);
    let theirs = pairing(&machine, "Sam's Pixel");
    let approval = grant(&account, &spare, &computer.id, &theirs, now());
    let approval = sign_grant(&new.key(), approval).expect("signed");
    let gone = removal(&account, spare.public().to_string(), now(), &third);
    testing::book().account(OWNER).removals.push(naming(gone, Vec::new()));
    machine.restart();
    barred(&machine, &spare.public().to_string()).await;
    assert!(!shows(&spare, &computer.id, approval).await, "after its removal");

    // Nobody says to look now. The computer looks when the phone connects, before the phone gets
    // anything.
    wait("the computer on the lost phone", || lost.connected()).await;
    let door = Door { computer: computer.id.clone(), pairing: pairing(&machine, "Sam's iPhone") };
    let gone = removal(&account, lost.id(), now(), &third);
    testing::book().account(OWNER).removals.push(naming(gone, vec![door]));
    let keys = lost.keys.clone();
    drop(lost);
    let lost = Phone::new(&machine, "lost", "Sam's iPhone", keys);
    wait("the computer to turn it away", || phones(&machine) == 1 && !lost.connected()).await;

    // A phone that was removed at the computer and paired again removes another from its app as
    // any phone does.
    let mut pair = add(&lost, &machine, &computer.id).await;
    assert_eq!(paired(&mut pair)["back"], json!(true));
    drop(pair);
    machine.remove(&pairing(&machine, "Sam's Pixel"));
    new.sign_in_as(OWNER).await;
    let mut pair = add(&new, &machine, &computer.id).await;
    assert_eq!(paired(&mut pair)["back"], json!(false));
    drop(pair);
    told(OWNER, &machine, &computer.id, &lost.id(), "Sam's iPhone").await;
    gets_into("the lost phone again", &new, &lost.id(), &at_it).await;
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off again", || phones(&machine) == 1).await;
    looked("the lost phone to be gone there", &new, |card| {
        card.waiting.is_empty() && card.devices.iter().all(|d| d.id != lost.id())
    })
    .await;

    // The computer is off while the new phone removes the lost one once more, and the account
    // loses the computer too. The phone says what is still to come.
    lost.sign_in_as(OWNER).await;
    let mut pair = add(&lost, &machine, &computer.id).await;
    assert_eq!(paired(&mut pair)["back"], json!(true));
    drop(pair);
    told(OWNER, &machine, &computer.id, &lost.id(), "Sam's iPhone").await;
    gets_into("the lost phone back", &new, &lost.id(), &at_it).await;
    machine.turn_off();
    new.core.remove_device(lost.id()).await.expect("removed");
    let off =
        Waiting { phone: "Sam's iPhone".into(), computer: computer.name.clone(), how: HowCut::Off };
    wait("the line about the computer", || new.account().waiting == vec![off.clone()]).await;
    {
        let mut book = testing::book();
        let listed = book.account(OWNER);
        listed.devices.retain(|d| d.key != computer.id);
        let gone = removal(&account, computer.id.clone(), now(), &third);
        listed.removals.push(gone);
    }
    // Turned on, it hears that it was taken off, and what was removed there first.
    machine.turn_on();
    wait("the computer to hear of it as it goes", || phones(&machine) == 1).await;
    wait("the computer to be signed out", || {
        ask(&machine, json!({"to": "status"}))["status"]["account"].is_null()
    })
    .await;

    // Removing the computer in the app makes the computer forget this phone, as ever.
    new.core.remove_machine(computer.id.clone()).await.expect("removed");
    wait("the computer to forget the phone", || phones(&machine) == 0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_could_not_save_a_removal_does_not_say_that_it_has_looked() {
    const WHO: &str = "mira@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, WHO);
    let lost = Phone::new(&machine, "lost", "Mira's iPhone", Arc::default());
    lost.sign_in_as(WHO).await;
    let computer = lost.account().devices.iter().find(|d| d.computer).expect("it").clone();
    add(&lost, &machine, &computer.id).await;
    wait("the computer to connect", || lost.connected()).await;
    let new = Phone::new(&machine, "new", "Mira's Pixel", Arc::default());
    new.sign_in_as(WHO).await;
    let at_it = [computer.name.as_str()];
    gets_into("the lost phone on the computer", &new, &lost.id(), &at_it).await;

    disk_takes_the_list(&machine, false);
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off", || !lost.connected()).await;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert!(!new.account().waiting.is_empty(), "the computer was taken at its word");

    disk_takes_the_list(&machine, true);
    wait("the computer to have it on its disk", || new.account().waiting.is_empty()).await;
}

/// The one that removed the lost phone is removed next, so that its word counts for nothing there.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_that_a_computer_could_not_save_is_not_done_once_its_signer_is_out() {
    const OWNER: &str = "lin@example.com";
    let mut machine = Machine::start();
    let (first, lost, new) = three_phones(&machine, OWNER).await;
    disk_takes_the_list(&machine, false);
    first.core.remove_device(lost.id()).await.expect("removed");
    looked("the removal on the new phone", &new, |card| !card.waiting.is_empty()).await;
    wait("the lost phone to be cut off", || phones(&machine) == 2).await;
    let gone = first.id();
    drop(first);
    new.core.remove_device(gone).await.expect("removed");
    wait("the other one to be cut off", || phones(&machine) == 1).await;
    // It is told of both again as the app comes to the front.
    new.core.active(false);
    new.core.active(true);
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    assert_eq!(new.account().waiting.len(), 2, "{:?}", new.account());

    machine.turn_off();
    disk_takes_the_list(&machine, true);
    machine.turn_on();
    wait("both to be out", || new.account().waiting.is_empty() && phones(&machine) == 1).await;
}

/// The list there can't be written, deleted or made again, as on a disk that went read-only.
fn disk_takes_the_list(machine: &Machine, it_does: bool) {
    use std::os::unix::fs::PermissionsExt;
    let root = machine.home.join(".kalareach");
    let bits = if it_does { [0o600, 0o700] } else { [0o400, 0o500] };
    for (path, bits) in [root.join("phones.json"), root].iter().zip(bits) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_account_is_cleared_by_whoever_reads_its_mail_when_they_say_so() {
    const OWNER: &str = "dee@example.com";
    let machine = Machine::start();
    let phone = Phone::new(&machine, "phone", "Dee's iPhone", Arc::default());
    let fill = || {
        let mut book = testing::book();
        let devices = &mut book.account(OWNER).devices;
        while devices.len() < testing::MOST_DEVICES {
            let key = SecretKey::generate().public().to_string();
            let (kind, name) = ("phone".into(), "Somebody".into());
            devices.push(Listed { key, kind, name, added: now(), phones: None });
        }
    };
    let other = Phone::new(&machine, "other", "Dee's Pixel", Arc::default());
    other.sign_in_as(OWNER).await;
    fill();

    phone.core.send_code(OWNER.into()).await.expect("a code is mailed");
    let full = phone.core.sign_in(OWNER.into(), testing::CODE.into()).await;
    assert!(matches!(full, Err(Trouble::Full { .. })), "{full:?}");
    assert!(phone.account().email.is_none());
    let card = phone.core.sign_in_alone(OWNER.into(), testing::CODE.into()).await;
    assert!(card.expect("signed in").devices.is_empty());
    assert_eq!(testing::book().account(OWNER).devices.len(), 1);
    looked("the other to be signed out", &other, |card| card.email.is_none()).await;

    // `kr sign-in` asks the same on a computer.
    fill();
    let said = ask(&machine, json!({"to": "sign_in", "email": OWNER}));
    assert_eq!(said["got"]["got"], "done", "{said}");
    let code = json!({"to": "sign_in_code", "email": OWNER, "code": testing::CODE});
    let said = ask(&machine, code.clone());
    assert_eq!(said["from"], "full", "{said}");
    let mut alone = code;
    alone["alone"] = true.into();
    let said = ask(&machine, alone);
    assert_eq!(said["got"]["got"], "done", "{said}");
    assert_eq!(testing::book().account(OWNER).devices.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_phone_signed_while_removed_counts_for_nothing_and_it_can_say_it_again() {
    const OWNER: &str = "rae@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    let (lost, new) = lost_and_new(&machine, OWNER).await;
    let devices = new.account().devices;
    let computer = devices.iter().find(|d| d.computer).expect("the computer").name.clone();
    wait("the computer on the new phone", || new.connected()).await;

    // The computer removes the new phone, which then removes the lost one. The computer doesn't
    // take it from that key, also once a person let it in again, and the app goes on saying who
    // can get in.
    machine.remove(&pairing(&machine, "New Pixel"));
    wait("the new phone to hear it", || !new.connected()).await;
    gets_into("the lost phone at the computer", &new, &lost.id(), &[computer.as_str()]).await;
    new.core.remove_device(lost.id()).await.expect("removed");
    // It has looked at the account, which isn't to have done it.
    let kept = |card: AccountCard| card.waiting.iter().any(|left| left.how == HowCut::Again);
    looked("the computer to keep the lost phone", &new, kept).await;
    let (_pair, code) = machine.show_code();
    new.core.pair(code.link(), new.seen.clone()).await.expect("paired again");
    wait("the computer on the new phone again", || new.connected()).await;
    gets_into("the lost phone still there", &new, &lost.id(), &[computer.as_str()]).await;
    assert_eq!(phones(&machine), 2);

    // Removed again, it goes.
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off", || phones(&machine) == 1).await;
    pairing(&machine, "New Pixel");
}

/// Whoever has the lost phone signs in on it with a code from the mail and removes the computer and
/// another phone. That must not begin to count when the phone turns up and is let in again.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_signed_on_a_lost_phone_counts_for_nothing_where_it_is_let_back_in() {
    const OWNER: &str = "pat@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    let (third, lost, new) = three_phones(&machine, OWNER).await;
    new.core.remove_device(lost.id()).await.expect("removed");
    wait("the lost phone to be cut off", || phones(&machine) == 2).await;

    let keys = lost.keys.clone();
    drop(lost);
    let lost = Phone::new(&machine, "lost", "Kim's iPad", keys);
    lost.sign_in_as(OWNER).await;
    let computer = lost.account().devices.iter().find(|d| d.computer).expect("it").id.clone();
    for device in [computer.clone(), third.id()] {
        lost.core.remove_device(device).await.expect("the account takes it");
    }
    let gone = |card: AccountCard| card.devices.iter().all(|d| !d.computer && d.id != third.id());
    looked("both to be off the account", &new, gone).await;
    // The clock of that phone can say anything.
    let account = testing::book().account(OWNER).id.clone();
    let signed = |made| removal(&account, computer.clone(), made, &lost.key());
    testing::book().account(OWNER).removals.push(signed(now() + 24 * 60 * 60_000));
    new.core.refresh_account().await.expect("looked");

    let (_waiting, joining, number, _) = asks(&lost, &new).await;
    joining.pick(number);
    assert!(matches!(new.ended().await, JoinStep::Done { .. }), "{:?}", new.step());
    lost.core.confirm_let_in();
    let stays = async |when| {
        for _ in 0..3 {
            new.core.refresh_account().await.expect("looked");
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        // A Mac cuts all of them once, when phones may come straight to it, and they come back.
        wait(when, || new.connected() && third.connected()).await;
        assert_eq!(phones(&machine), 2, "{when}");
        assert!(new.account().waiting.is_empty(), "{when}: {:?}", new.account());
    };
    stays("all to stay after it was let in").await;

    // One that this phone hears of only now, from before it was back.
    testing::book().account(OWNER).removals.push(signed(now() - 60_000));
    stays("all to stay after a late one").await;

    // What it signs from now on counts as before.
    testing::book().account(OWNER).removals.push(signed(now()));
    looked("the computer to go", &new, |_| !new.connected()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_is_added_again_stays_on_a_new_phone() {
    const OWNER: &str = "ola@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    let old = Phone::new(&machine, "old", "Ola's iPhone", Arc::default());
    old.sign_in_as(OWNER).await;
    let computer = old.account().devices.iter().find(|d| d.computer).expect("it").id.clone();
    add(&old, &machine, &computer).await;
    // Another phone has the computer too, and isn't looking while it is removed and added again.
    let away = Phone::new(&machine, "away", "Ola's iPad", Arc::default());
    away.sign_in_as(OWNER).await;
    add(&away, &machine, &computer).await;
    wait("the computer on the iPad", || away.connected()).await;
    let keys = away.keys.clone();
    drop(away);
    old.core.remove_device(computer.clone()).await.expect("removed");
    wait("the computer to be signed out", || {
        ask(&machine, json!({"to": "status"}))["status"]["account"].is_null()
    })
    .await;
    sign_in_machine(&machine, OWNER);
    old.core.refresh_account().await.expect("listed");
    add(&old, &machine, &computer).await;
    wait("the computer again", || old.connected()).await;

    let new = Phone::new(&machine, "new", "Ola's Pixel", Arc::default());
    new.sign_in_as(OWNER).await;
    let (waiting, joining, number, numbers) = asks(&new, &old).await;
    assert!(numbers.contains(&number), "{numbers:?} {number}");
    joining.pick(number);
    assert!(matches!(old.ended().await, JoinStep::Done { .. }), "{:?}", old.step());
    drop(waiting);
    new.core.confirm_let_in();
    wait("the computer on the new phone", || new.connected()).await;

    let away = Phone::new(&machine, "away", "Ola's iPad", keys);
    let here = |phone: &Phone| phone.account().devices.iter().any(|d| d.id == computer && d.here);
    for phone in [&away, &new] {
        phone.core.refresh_account().await.expect("looked");
        phone.core.refresh_account().await.expect("looked again");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(here(phone), "the computer was dropped: {:?}", phone.account());
    }
    wait("the computer on the iPad again", || away.connected()).await;

    // Nor once it is off the account again, and the old removal is all that says anything of it.
    ask(&machine, json!({"to": "sign_out"}));
    for phone in [&away, &new] {
        phone.core.refresh_account().await.expect("looked");
        phone.core.refresh_account().await.expect("looked again");
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(phone.connected(), "the computer was dropped: {:?}", phone.account());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_is_added_again_stays_while_our_server_is_down() {
    const OWNER: &str = "ria@example.com";
    let (machine, mut other) = (Machine::start(), Machine::start());
    let old = Phone::new(&machine, "old", "Ria's iPhone", Arc::default());
    sign_in_machine(&machine, OWNER);
    old.sign_in_as(OWNER).await;
    let computers = || old.account().devices.into_iter().filter(|d| d.computer);
    let computer = computers().next().expect("it").id;
    add(&old, &machine, &computer).await;
    sign_in_machine(&other, OWNER);
    looked("the other computer", &old, |_| computers().any(|d| d.id != computer)).await;
    let second = computers().find(|d| d.id != computer).expect("the other").id;
    add(&old, &other, &second).await;
    // The other computer looks as it starts, and passes the removal on to each phone from now on.
    old.core.remove_device(computer.clone()).await.expect("removed");
    other.restart();
    barred(&other, &computer).await;
    wait("the computer to be signed out", || {
        ask(&machine, json!({"to": "status"}))["status"]["account"].is_null()
    })
    .await;
    sign_in_machine(&machine, OWNER);
    looked("the computer again", &old, |_| computers().any(|d| d.id == computer)).await;
    add(&old, &machine, &computer).await;

    // A new phone that has yet to hear of the removal first does so from there, with nobody to
    // say that the computer signed in again since.
    other.turn_off();
    let removals = std::mem::take(&mut testing::book().account(OWNER).removals);
    let new = Phone::new(&machine, "new", "Ria's Pixel", Arc::default());
    new.sign_in_as(OWNER).await;
    let (_waiting, joining, number, _) = asks(&new, &old).await;
    joining.pick(number);
    assert!(matches!(old.ended().await, JoinStep::Done { .. }), "{:?}", old.step());
    new.core.confirm_let_in();
    let connected = |id: &str| {
        let cards = new.seen.cards.lock().unwrap();
        cards.iter().any(|card| card.machine.id == id && card.link == MachineLink::Connected)
    };
    wait("the computer on the new phone", || connected(&computer)).await;
    {
        let mut book = testing::book();
        let account = book.account(OWNER);
        (account.removals, account.down) = (removals, true);
    }
    other.turn_on();
    let (_shown, code) = other.show_code();
    new.core.pair(code.link(), new.seen.clone()).await.expect("paired");
    wait("the other computer on the new phone", || connected(&second)).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert!(connected(&computer), "the computer was dropped");
    testing::book().account(OWNER).down = false;
    new.core.refresh_account().await.expect("looked");
    assert!(connected(&computer), "the computer was dropped later");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_phone_s_removal_passed_on_by_another_counts_for_nothing_where_it_was_removed() {
    const OWNER: &str = "cy@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    let lost = Phone::new(&machine, "lost", "Cy's iPhone", Arc::default());
    lost.sign_in_as(OWNER).await;
    let devices = lost.account().devices;
    let computer = devices.iter().find(|d| d.computer).expect("it").clone();
    add(&lost, &machine, &computer.id).await;

    // The new phone is let in by the lost one, so that it takes its removals.
    let new = Phone::new(&machine, "new", "Cy's Pixel", Arc::default());
    new.sign_in_as(OWNER).await;
    let (waiting, joining, number, _numbers) = asks(&new, &lost).await;
    joining.pick(number);
    assert!(matches!(lost.ended().await, JoinStep::Done { .. }), "{:?}", lost.step());
    drop(waiting);
    new.core.confirm_let_in();
    wait("the computer on the new phone", || new.connected()).await;
    let other = Phone::new(&machine, "other", "Cy's iPad", Arc::default());
    other.sign_in_as(OWNER).await;
    let (_pair, code) = machine.show_code();
    other.core.pair(code.link(), other.seen.clone()).await.expect("paired");
    gets_into("the iPad at the computer", &lost, &other.id(), &[computer.name.as_str()]).await;

    // The person removes the lost phone at the computer and signs that out, so that only a phone
    // can tell it anything.
    machine.remove(&pairing(&machine, "Cy's iPhone"));
    wait("the lost phone to hear it", || !lost.connected()).await;
    ask(&machine, json!({"to": "sign_out"}));
    lost.core.remove_device(other.id()).await.expect("removed");
    // The computer doesn't take it, and says so: the line stays, as one for kr remove.
    let kept = |card: AccountCard| {
        card.waiting.iter().any(|left| left.computer == computer.name && left.how == HowCut::Again)
    };
    looked("the computer to keep the iPad", &new, kept).await;
    assert_eq!(phones(&machine), 2, "the lost phone's removal was taken");

    // The line stays over a restart of the app, until it is put away.
    let keys = new.keys.clone();
    drop(new);
    let new = Phone::new(&machine, "new", "Cy's Pixel", keys);
    looked("the line after a restart", &new, kept).await;
    let line = new.account().waiting.into_iter().find(|left| left.how == HowCut::Again);
    new.core.hide_waiting(line.expect("the line"));
    wait("the line put away", || new.account().waiting.is_empty()).await;

    // A server that lies names another first signer in the lost phone's removal. The phone that
    // passes it on adds who it had it from, so the computer still knows.
    let account = testing::book().account(OWNER).id.clone();
    let mut forged = removal(&account, other.id(), now(), &lost.key());
    forged.earlier = vec![SecretKey::from_bytes(&[31; 32]).public().to_string()];
    testing::book().account(OWNER).removals.push(forged);
    looked("the computer to keep the iPad again", &new, kept).await;
    assert_eq!(phones(&machine), 2, "the lost phone's removal was taken");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_out_with_no_phones_says_nothing_of_phones() {
    let machine = Machine::start();
    sign_in_machine(&machine, "sol@example.com");
    let said = ask(&machine, json!({"to": "sign_out"}));
    assert_eq!(said["got"]["text"], "Signed out.", "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn kr_uninstall_takes_the_computer_off_the_account() {
    // Many people stop a program before they remove it.
    for (owner, before) in [("uli@example.com", None), ("ulla@example.com", Some("stop"))] {
        let machine = Machine::start();
        sign_in_machine(&machine, owner);
        assert_eq!(testing::book().account(owner).devices.len(), 1);
        if let Some(before) = before {
            said(&machine, &[before]);
        }
        let said = said(&machine, &["uninstall", "--yes"]);
        assert!(said.starts_with("Signed out.\nKalaReach is removed."), "{said}");
        assert_eq!(testing::book().account(owner).devices.len(), 0, "{before:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn kr_uninstall_says_so_where_the_computer_stays_on_the_account() {
    const OWNER: &str = "ugo@example.com";
    let machine = Machine::start();
    sign_in_machine(&machine, OWNER);
    testing::book().account(OWNER).down = true;
    let said = said(&machine, &["uninstall", "--yes"]);
    assert!(said.contains("so your phone may still list this computer.\nKalaReach is"), "{said}");
}

/// What a `kr` command that works prints.
fn said(machine: &Machine, args: &[&str]) -> String {
    let done = machine::kr(&machine.home).args(args).output().expect("kr runs");
    assert!(done.status.success(), "{done:?}");
    String::from_utf8(done.stdout).expect("text")
}

/// Runs `kr sign-in` in a terminal and types each answer after its question. Returns the screen up
/// to `last`.
#[cfg(unix)]
fn sign_in_at_a_terminal(home: &Path, email: &str, answers: &[(&str, &str)], last: &str) -> String {
    let (mut screen, mut keys) = (0, 0);
    // SAFETY: fills in the two descriptors.
    let opened = unsafe {
        libc::openpty(
            &mut screen,
            &mut keys,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    for end in [screen, keys] {
        // SAFETY: sets a flag on a descriptor of our own.
        unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: both were just opened, and nothing else owns them.
    let (mut screen, keys) = unsafe { (File::from_raw_fd(screen), File::from_raw_fd(keys)) };
    let mut command = machine::kr(home);
    command.args(["sign-in", email]);
    command.stdin(keys.try_clone().unwrap()).stdout(keys.try_clone().unwrap()).stderr(keys);
    let mut kr = command.spawn().expect("kr starts");
    drop(command);
    let (read, chunks) = std::sync::mpsc::channel();
    let mut from = screen.try_clone().unwrap();
    std::thread::spawn(move || {
        let mut chunk = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut chunk) {
            let _ = read.send(chunk[..n].to_vec());
        }
    });
    let mut seen = Vec::new();
    let mut until = |wanted: &str| {
        // Not for each piece: a code on the screen counts down for ever.
        let end = Instant::now() + SOON;
        while !String::from_utf8_lossy(&seen).contains(wanted) {
            let chunk = chunks.recv_timeout(end.saturating_duration_since(Instant::now()));
            let screen = String::from_utf8_lossy(&seen).into_owned();
            seen.extend(chunk.unwrap_or_else(|_| panic!("no {wanted:?} on {screen:?}")));
        }
    };
    for (question, answer) in answers {
        until(question);
        screen.write_all(format!("{answer}\n").as_bytes()).unwrap();
    }
    until(last);
    let _ = kr.kill();
    let _ = kr.wait();
    String::from_utf8_lossy(&seen).into_owned()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn kr_sign_in_on_a_full_account_signs_nothing_out_without_a_yes() {
    const OWNER: &str = "vic@example.com";
    let machine = Machine::start();
    let phone = Phone::new(&machine, "phone", "Vic's iPhone", Arc::default());
    phone.sign_in_as(OWNER).await;
    while testing::book().account(OWNER).devices.len() < testing::MOST_DEVICES {
        let key = SecretKey::generate().public().to_string();
        let (kind, name) = ("phone".into(), "Somebody".into());
        let listed = Listed { key, kind, name, added: now(), phones: None };
        testing::book().account(OWNER).devices.push(listed);
    }

    let code = ("Type it here: ", testing::CODE);
    let asked = "This account is full. Sign everything else out and carry on here? [y/N] ";
    let home = machine.home.clone();
    let no = sign_in_at_a_terminal(&home, OWNER, &[code, ("[y/N] ", "")], "Not signed in.");
    assert!(no.contains(asked), "{no}");
    assert_eq!(testing::book().account(OWNER).devices.len(), testing::MOST_DEVICES);

    let yes = sign_in_at_a_terminal(&home, OWNER, &[code, ("[y/N] ", "y")], "Signed in as");
    assert!(yes.contains(asked), "{yes}");
    assert_eq!(testing::book().account(OWNER).devices.len(), 1);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn kr_sign_in_shows_a_code_only_while_no_phone_can_get_in() {
    const OWNER: &str = "wes@example.com";
    let machine = Machine::start();
    let home = machine.home.clone();
    let code = [("Type it here: ", testing::CODE)];
    // A phone that is only on the account needs the computer to wait for it.
    let phone = Phone::new(&machine, "phone", "Wes's iPhone", Arc::default());
    phone.sign_in_as(OWNER).await;
    let first = sign_in_at_a_terminal(&home, OWNER, &code, "Code: ");
    assert!(first.contains("Signed in as wes@example.com."), "{first}");
    ask(&machine, json!({"to": "sign_out"}));

    let (_pair, shown) = machine.show_code();
    phone.core.pair(shown.link(), phone.seen.clone()).await.expect("paired");
    let last = "Type kr pair to add another phone.\r\n";
    let done = "Signed in as wes@example.com.\r\nThis computer shows up in the app by itself. ";
    for answers in [&code[..], &[]] {
        let said = sign_in_at_a_terminal(&home, OWNER, answers, last);
        assert!(said.ends_with(&format!("{done}{last}")), "{said}");
    }
}
