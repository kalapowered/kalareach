// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Pairing end to end: two endpoints, a relay and a pairing server on this computer.

use kr_net::iroh::endpoint::Connection;
use kr_net::iroh::{Endpoint, SecretKey};
use kr_net::{About, Code, Frames, Intro, NewPhone, Offer, PairError, Paired, Tried, send};
use kr_wire::{
    Event, Machine, MachineSettings, Open, Os, PairFromMachine, PairFromPhone, PairRefused,
};
use spake2::{Ed25519Group, Identity, Password, Spake2};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A machine that shows one code and keeps a list of phones.
struct Host {
    endpoint: Endpoint,
    key: SecretKey,
    offer: Mutex<Arc<Offer>>,
    phones: Mutex<Vec<NewPhone>>,
    tried: Mutex<Vec<Tried>>,
    /// Drop the pairing connection at the moment the phone is kept, before it hears of it.
    break_after_keep: std::sync::atomic::AtomicBool,
}

impl Host {
    async fn start() -> Arc<Host> {
        kr_net::testing::local();
        let key = SecretKey::generate();
        let alpns: [&[u8]; 2] = [kr_wire::ALPN, kr_wire::PAIR_ALPN];
        let endpoint = kr_net::endpoint(key.clone(), &alpns).await.unwrap();
        let offer = Mutex::new(Arc::new(Offer::new(key.public())));
        let host = Arc::new(Host {
            endpoint,
            key,
            offer,
            phones: Mutex::default(),
            tried: Mutex::default(),
            break_after_keep: false.into(),
        });
        host.endpoint.online().await;
        host.announce().await;
        tokio::spawn(host.clone().accept());
        host
    }

    fn offer(&self) -> Arc<Offer> {
        self.offer.lock().unwrap().clone()
    }

    fn code(&self) -> Code {
        self.offer().code().clone()
    }

    async fn show(&self, offer: Offer) {
        *self.offer.lock().unwrap() = Arc::new(offer);
        self.announce().await;
    }

    async fn announce(&self) {
        let label = self.code().label().to_owned();
        Intro::new(&self.endpoint).announce(&self.key, &label, kr_net::LIVES).await.unwrap();
    }

    async fn accept(self: Arc<Host>) {
        while let Some(incoming) = self.endpoint.accept().await {
            let host = self.clone();
            tokio::spawn(async move {
                let Ok(connection) = incoming.await else { return };
                if connection.alpn() == kr_wire::PAIR_ALPN {
                    host.pairing(connection).await;
                } else {
                    host.paired(connection).await;
                }
            });
        }
    }

    async fn pairing(&self, connection: Connection) {
        let offer = self.offer();
        let tried = offer
            .serve(
                &connection,
                "Studio Mac",
                || {},
                |phone| {
                    let mut phones = self.phones.lock().unwrap();
                    phones.retain(|other| other.key != phone.key);
                    phones.push(phone.clone());
                    if self.break_after_keep.load(std::sync::atomic::Ordering::Relaxed) {
                        connection.close(9u32.into(), b"");
                    }
                    true
                },
            )
            .await;
        self.tried.lock().unwrap().push(tried);
    }

    /// The least of the paired phones' protocol: a welcome for a phone on the list.
    async fn paired(&self, connection: Connection) {
        let known =
            self.phones.lock().unwrap().iter().find(|p| p.key == connection.remote_id()).cloned();
        let Some(phone) = known else {
            connection.close(kr_wire::closed::NOT_PAIRED.into(), b"");
            return;
        };
        let (mut to, from) = connection.accept_bi().await.unwrap();
        let _: Option<Open> = Frames::new(from).next().await.unwrap();
        let machine = Machine {
            id: self.key.public().to_string(),
            name: "Studio Mac".into(),
            os: Os::Mac,
            system: String::new(),
            version: String::new(),
            home: String::new(),
            can_show_windows: true,
            updating: false,
            settings: MachineSettings::default(),
        };
        let welcome = Event::Welcome {
            wire: kr_wire::WIRE,
            pairing: phone.pairing,
            machine,
            sessions: Vec::new(),
            asks: Vec::new(),
            apps: Vec::new(),
            removals: Vec::new(),
        };
        send(&mut to, &welcome).await.unwrap();
        connection.closed().await;
    }

    fn phones(&self) -> Vec<NewPhone> {
        self.phones.lock().unwrap().clone()
    }
}

async fn phone() -> Endpoint {
    kr_net::testing::local();
    kr_net::endpoint(SecretKey::generate(), &[]).await.unwrap()
}

fn about() -> About {
    About { name: "Riley's iPhone".into(), system: "iOS 27.2".into() }
}

async fn pair(phone: &Endpoint, code: &Code) -> Result<Paired, PairError> {
    kr_net::pair(phone, code, &about(), |_| {}, |_| true).await
}

/// A code with the same label as `code` and another secret.
fn wrong(code: &Code) -> Code {
    let label = code.label().to_owned();
    loop {
        let other = Code::new().to_string().replace('-', "");
        let other = Code::read(&format!("{label}{}", &other[3..])).unwrap();
        if &other != code {
            return other;
        }
    }
}

#[tokio::test]
async fn pairs_and_the_code_is_used_up() {
    let host = Host::start().await;
    let phone = phone().await;
    let mut kept = None;
    let paired = kr_net::pair(
        &phone,
        &host.code(),
        &about(),
        |_| {},
        |p| {
            kept = Some(p.clone());
            true
        },
    )
    .await
    .unwrap();
    assert_eq!(kept, Some(paired.clone()));
    assert_eq!(paired.machine, host.key.public());
    assert_eq!(paired.name, "Studio Mac");
    let phones = host.phones();
    assert_eq!(phones.len(), 1);
    assert_eq!(phones[0].key, phone.id());
    assert_eq!(phones[0].pairing, paired.pairing);
    assert_eq!(phones[0].name, "Riley's iPhone");
    assert!(host.offer().is_over());

    // Another phone that knows the code hears that it was used, and so does the machine.
    // Wrong codes before it don't keep it from hearing so.
    let second = self::phone().await;
    for _ in 0..4 {
        assert_eq!(pair(&second, &wrong(&host.code())).await, Err(PairError::Over));
    }
    assert_eq!(pair(&second, &host.code()).await, Err(PairError::Used));
    // The phone that used it is nobody to warn of.
    assert_eq!(pair(&phone, &host.code()).await, Err(PairError::Over));
    assert_eq!(host.phones().len(), 1);
    while host.tried.lock().unwrap().len() < 7 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let tried = host.tried.lock().unwrap();
    assert_eq!(tried.iter().filter(|tried| **tried == Tried::Used).count(), 1, "{tried:?}");
}

#[tokio::test]
async fn three_wrong_codes_kill_the_code() {
    let host = Host::start().await;
    let phone = phone().await;
    for _ in 0..3 {
        assert_eq!(pair(&phone, &wrong(&host.code())).await, Err(PairError::Wrong));
    }
    assert!(host.offer().is_over());
    // Used up, with most of its five minutes left: `kr pair` waits them out before the next one.
    assert!(host.offer().time_left() > Duration::from_secs(4 * 60));
    assert_eq!(pair(&phone, &host.code()).await, Err(PairError::Over));
    assert!(host.phones().is_empty());
    while host.tried.lock().unwrap().len() < 3 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let tried = host.tried.lock().unwrap();
    assert_eq!(
        tried[..3],
        [Tried::Wrong { left: 2 }, Tried::Wrong { left: 1 }, Tried::Wrong { left: 0 }]
    );
}

#[tokio::test]
async fn two_wrong_codes_leave_one_try() {
    let host = Host::start().await;
    let phone = phone().await;
    for _ in 0..2 {
        assert_eq!(pair(&phone, &wrong(&host.code())).await, Err(PairError::Wrong));
    }
    pair(&phone, &host.code()).await.unwrap();
}

#[tokio::test]
async fn parallel_tries_gain_nothing() {
    let host = Host::start().await;
    let mut tries = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let code = wrong(&host.code());
        tries.spawn(async move { pair(&phone().await, &code).await });
    }
    let results: Vec<_> = tries.join_all().await;
    let counted = results.iter().filter(|r| **r == Err(PairError::Wrong)).count();
    assert_eq!(counted, 3, "{results:?}");
    assert_eq!(pair(&phone().await, &host.code()).await, Err(PairError::Over));
}

#[tokio::test]
async fn an_old_code_and_an_expired_code_do_nothing() {
    let host = Host::start().await;
    let phone = phone().await;
    let old = host.code();
    host.show(Offer::new(host.key.public())).await;
    // The server may still name this machine under the old label.
    let got = pair(&phone, &old).await;
    assert!(matches!(got, Err(PairError::Over | PairError::NothingShowing)), "{got:?}");

    host.show(Offer::new(host.key.public()).living(Duration::from_millis(1))).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(pair(&phone, &host.code()).await, Err(PairError::Over));
    assert!(host.phones().is_empty());

    let nowhere = Code::new();
    assert_eq!(pair(&phone, &nowhere).await, Err(PairError::NothingShowing));
}

#[tokio::test]
async fn says_that_too_many_pair_from_this_network() {
    let phone = phone().await;
    let code = Code::new();
    kr_net::testing::too_many(code.label());
    assert_eq!(pair(&phone, &code).await, Err(PairError::TooMany));
}

#[tokio::test]
async fn a_phone_that_cannot_save_pairs_nothing() {
    let host = Host::start().await;
    let phone = phone().await;
    let got = kr_net::pair(&phone, &host.code(), &about(), |_| {}, |_| false).await;
    assert_eq!(got, Err(PairError::NotKept));
    assert!(host.phones().is_empty());
    // The code is still good.
    pair(&phone, &host.code()).await.unwrap();
}

#[tokio::test]
async fn a_lost_answer_is_asked_for_again() {
    let host = Host::start().await;
    host.break_after_keep.store(true, std::sync::atomic::Ordering::Relaxed);
    let phone = phone().await;
    let paired = pair(&phone, &host.code()).await.unwrap();
    assert_eq!(host.phones()[0].pairing, paired.pairing);
}

/// Somebody else leaves a key under the same label, or the server names one: it doesn't know the
/// code, so the phone goes on to the machine that does.
#[tokio::test]
async fn a_stranger_under_the_same_label_gets_nowhere() {
    let host = Host::start().await;
    let stranger = Host::start().await;
    let label = host.code().label().to_owned();
    // The stranger claims the label after the real machine, as whoever saw the code would have to.
    Intro::new(&stranger.endpoint).announce(&stranger.key, &label, kr_net::LIVES).await.unwrap();
    let phone = phone().await;
    let paired = pair(&phone, &host.code()).await.unwrap();
    assert_eq!(paired.machine, host.key.public());
    assert!(stranger.phones().is_empty());
}

/// A key under `label` that answers as a machine does, to learn what a phone tells it. It counts
/// the proofs that it gets.
async fn rogue(label: String, proofs: Arc<AtomicUsize>) -> Endpoint {
    let key = SecretKey::generate();
    let endpoint = kr_net::endpoint(key.clone(), &[kr_wire::PAIR_ALPN]).await.unwrap();
    endpoint.online().await;
    Intro::new(&endpoint).announce(&key, &label, kr_net::LIVES).await.unwrap();
    let accepting = endpoint.clone();
    tokio::spawn(async move {
        while let Some(incoming) = accepting.accept().await {
            let proofs = proofs.clone();
            tokio::spawn(async move {
                let Ok(connection) = incoming.await else { return };
                let Ok((mut to, from)) = connection.accept_bi().await else { return };
                let mut from = Frames::new(from);
                let Ok(Some(PairFromPhone::Start { .. })) = from.next().await else { return };
                let guess = Spake2::<Ed25519Group>::start_b(
                    &Password::new(b"a guess"),
                    &Identity::new(b"phone"),
                    &Identity::new(b"machine"),
                );
                send(&mut to, &PairFromMachine::Start { spake: guess.1 }).await.unwrap();
                let Ok(Some(PairFromPhone::Confirm { .. })) = from.next().await else { return };
                proofs.fetch_add(1, Ordering::SeqCst);
                let why = PairRefused::Wrong;
                send(&mut to, &PairFromMachine::No { why }).await.unwrap();
                connection.closed().await;
            });
        }
    });
    endpoint
}

#[tokio::test]
async fn a_try_of_the_phone_shows_one_machine_that_it_knows_the_code() {
    let proofs = Arc::new(AtomicUsize::new(0));
    let phone = phone().await;

    // Keys that are left after the code showed come after the real one and learn nothing.
    let host = Host::start().await;
    let mut rogues = Vec::new();
    for _ in 0..3 {
        rogues.push(rogue(host.code().label().to_owned(), proofs.clone()).await);
    }
    let paired = pair(&phone, &host.code()).await.unwrap();
    assert_eq!(paired.machine, host.key.public());
    assert_eq!(proofs.load(Ordering::SeqCst), 0);

    // Keys that were there first cost the try, and only one of them hears the proof.
    let host = Host::start().await;
    for _ in 0..3 {
        rogues.push(rogue(host.code().label().to_owned(), proofs.clone()).await);
    }
    host.announce().await;
    assert_eq!(pair(&phone, &host.code()).await, Err(PairError::Wrong));
    assert_eq!(proofs.load(Ordering::SeqCst), 1);
    assert!(host.phones().is_empty());
}
