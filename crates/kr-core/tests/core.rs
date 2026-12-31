// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What the apps do with the core, against a machine in this process and a relay on this computer,
//! with the connection breaking in the middle.

mod machine;

use kr_core::*;
use kr_net::iroh::SecretKey;
use kr_wire::push::{Note, NoteWhat, SEAL_AAD, SEAL_VERSION};
use kr_wire::{Answer, Item, ScreenText, Session, TermSize, What, When};
use machine::{Fake, SESSION, page};
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Default)]
struct Keychain(Mutex<HashMap<String, Vec<u8>>>, AtomicBool);

impl Keychain {
    /// As before the first unlock of a phone that has just started.
    fn lock_it(&self, locked: bool) {
        self.1.store(locked, Ordering::SeqCst);
    }
}

impl SecretStore for Keychain {
    fn load(&self, name: String) -> Result<Option<Vec<u8>>, Unreadable> {
        if self.1.load(Ordering::SeqCst) {
            return Err(Unreadable::Locked);
        }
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
struct Screen {
    cards: Mutex<Vec<MachineCard>>,
    over: Mutex<Vec<String>>,
    items: Mutex<Vec<Item>>,
    sending: Mutex<Vec<Sending>>,
    drawn: Mutex<Vec<u8>>,
    problems: Mutex<Vec<String>>,
    progress: Mutex<u64>,
    steps: Mutex<Vec<PairStep>>,
    /// All that the conversation was told of the connection.
    links: Mutex<Vec<MachineLink>>,
}

impl MachinesListener for Screen {
    fn machines(&self, machines: Vec<MachineCard>) {
        *self.cards.lock().unwrap() = machines;
    }
    fn ask_over(&self, _machine: String, ask: String, _over: kr_wire::AskOver) {
        self.over.lock().unwrap().push(ask);
    }
}

impl ConversationListener for Screen {
    fn items(&self, items: Vec<Item>, fresh: bool, _older: bool) {
        let mut held = self.items.lock().unwrap();
        if fresh {
            held.clear();
        }
        for item in items {
            match held.iter_mut().find(|h| h.id == item.id) {
                Some(old) => *old = item,
                None => held.push(item),
            }
        }
        held.sort_by_key(|item| item.place);
    }
    fn sending(&self, sending: Vec<Sending>) {
        *self.sending.lock().unwrap() = sending;
    }
    fn session(&self, _session: Session) {}
    fn screen(&self, _screen: Option<ScreenText>) {}
    fn link(&self, link: MachineLink) {
        self.links.lock().unwrap().push(link);
    }
    fn ended(&self) {}
}

impl TerminalScreen for Screen {
    fn clear(&self) {
        self.drawn.lock().unwrap().clear();
    }
    fn draw(&self, bytes: Vec<u8>) {
        self.drawn.lock().unwrap().extend(bytes);
    }
    fn size(&self, _size: TermSize) {}
    fn link(&self, _link: MachineLink) {}
    fn problem(&self, text: String) {
        self.problems.lock().unwrap().push(text);
    }
    fn ended(&self) {}
}

impl TransferProgress for Screen {
    fn progress(&self, done: u64, _total: u64) -> bool {
        *self.progress.lock().unwrap() = done;
        true
    }
}

impl PairListener for Screen {
    fn step(&self, step: PairStep) {
        self.steps.lock().unwrap().push(step);
    }
}

fn folder(name: &str) -> Folder {
    // A number too: two tests of one name would take each other's files away.
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let (of, count) = (std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    let folder = std::env::temp_dir().join(format!("kr-core-test-{name}-{of}-{count}"));
    let _ = std::fs::remove_dir_all(&folder);
    Folder(folder.to_string_lossy().into_owned())
}

/// The app's folder of one test, which goes when the test is over.
struct Folder(String);

impl std::ops::Deref for Folder {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for Folder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<std::path::Path> for Folder {
    fn as_ref(&self) -> &std::path::Path {
        self.0.as_ref()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn setup(folder: &str) -> CoreSetup {
    CoreSetup {
        folder: folder.into(),
        phone: "Test iPhone".into(),
        system: "iOS 27.2".into(),
        version: "0.1.0 (1)".into(),
    }
}

async fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let started = Instant::now();
    while !until() {
        assert!(started.elapsed() < Duration::from_secs(20), "waited too long for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

struct Phone {
    core: Arc<Core>,
    keep: Arc<Keychain>,
    screen: Arc<Screen>,
    _watch: Arc<Watch>,
    folder: Folder,
}

/// An app has one core, and an answer from a notification goes over the one that was made last. So
/// a test of those answers keeps the others from making theirs meanwhile.
static LAST: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

async fn made(folder: &str, keep: Arc<Keychain>) -> Arc<Core> {
    let _turn = LAST.read().await;
    Core::new(setup(folder), keep).expect("a core")
}

/// A core that is paired with the machine and connected to it.
async fn paired(name: &str, fake: &Fake) -> Phone {
    let folder = folder(name);
    let keep = Arc::new(Keychain::default());
    let core = made(&folder, keep.clone()).await;
    let screen = Arc::new(Screen::default());
    let watch = core.watch_machines(screen.clone());
    core.active(true);
    let id = core.pair(fake.code().await, screen.clone()).await.expect("paired");
    assert_eq!(id, fake.id);
    wait("the machine", || {
        screen.cards.lock().unwrap().first().is_some_and(|c| c.link == MachineLink::Connected)
    })
    .await;
    Phone { core, keep, screen, _watch: watch, folder }
}

fn said(screen: &Screen) -> Vec<String> {
    let items = screen.items.lock().unwrap();
    let said = items.iter().filter_map(|item| match &item.what {
        What::Said { text, .. } => Some(text.clone()),
        _ => None,
    });
    said.collect()
}

impl Phone {
    fn say(&self, fake: &Fake, text: &str) {
        self.core.say(fake.id.clone(), SESSION.into(), 1, text.into(), Vec::new(), When::Queue);
    }

    fn file(&self, size: usize) -> (String, Vec<u8>) {
        let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let path = format!("{}/photo.bin", self.folder);
        std::fs::write(&path, &bytes).expect("written");
        (path, bytes)
    }

    async fn upload(&self, fake: &Fake, path: String) -> Result<Attachment, Trouble> {
        let (machine, name) = (fake.id.clone(), "photo.bin".to_owned());
        self.core.upload(machine, SESSION.into(), path, name, self.screen.clone()).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_does_everything() {
    let fake = Fake::start().await;
    let phone = paired("everything", &fake).await;
    let (core, screen) = (&phone.core, &phone.screen);
    let steps = screen.steps.lock().unwrap().clone();
    assert_eq!(steps[..3], [PairStep::Looking, PairStep::Connecting, PairStep::Checking]);
    assert!(matches!(steps.last(), Some(PairStep::Done { name, .. }) if name == "Studio Mac"));
    assert_eq!(screen.cards.lock().unwrap()[0].sessions[0].title, "Claude Code");

    // Conversation: what is sent shows at once and then as the machine's own item, once.
    let talk = core.watch_conversation(fake.id.clone(), SESSION.into(), screen.clone());
    phone.say(&fake, "hello");
    wait("the item", || said(screen) == ["hello"]).await;
    wait("nothing left to send", || screen.sending.lock().unwrap().is_empty()).await;
    assert_eq!(talk.output("i1".into()).await.expect("output"), "all of it");

    // An ask: the first answer counts.
    fake.ask("a1");
    wait("the ask", || screen.cards.lock().unwrap()[0].asks.len() == 1).await;
    let allow = Answer::Allow { always: None };
    core.answer(fake.id.clone(), "a1".into(), allow.clone()).await.expect("answered");
    wait("the ask to end", || screen.cards.lock().unwrap()[0].asks.is_empty()).await;
    assert_eq!(*screen.over.lock().unwrap(), ["a1"]);
    let again = core.answer(fake.id.clone(), "a1".into(), allow).await;
    assert!(matches!(again, Err(Trouble::Refused { why: kr_wire::Why::AlreadyAnswered, .. })));

    // Terminal.
    let size = TermSize { cols: 60, rows: 30 };
    let terminal = core.terminal(fake.id.clone(), SESSION.into(), size, screen.clone());
    fake.print(b"$ \x1b[c\x1b[6n");
    terminal.type_in(b"ls\r".to_vec());
    wait("the echo", || *screen.drawn.lock().unwrap() == b"$ ls\r").await;
    wait("the machine to hear how far it is drawn", || fake.done(|d| d.seen == 12)).await;

    // Files.
    let (path, bytes) = phone.file(3_000_000);
    let file = phone.upload(&fake, path).await.expect("uploaded");
    assert_eq!(file.file.path, "/tmp/photo.bin");
    assert_eq!(*screen.progress.lock().unwrap(), 3_000_000);
    let here =
        core.download(fake.id.clone(), file.file.path, screen.clone()).await.expect("downloaded");
    assert!(std::path::Path::new(&here).ends_with("photo.bin"));
    assert!(std::fs::read(&here).expect("there") == bytes);

    // A web app on the machine. Its port is taken here, because both are this computer.
    let port = page().await;
    let web = core.open_web_app(fake.id.clone(), port).await.expect("opened");
    let url = web.url("/admin?tab=2".into());
    let (host, knock) = url.strip_prefix("http://localhost:").unwrap().split_once('/').unwrap();
    let local: u16 = host.parse().unwrap();
    assert_ne!(local, port);
    for address in ["127.0.0.1", "::1"] {
        let get = async |target: &str, cookie: &str| {
            let mut tcp = tokio::net::TcpStream::connect((address, local)).await.expect("listens");
            let request =
                format!("GET {target} HTTP/1.1\r\nhost: localhost:{local}\r\n{cookie}\r\n");
            tcp.write_all(request.as_bytes()).await.expect("sent");
            let mut reply = String::new();
            tcp.read_to_string(&mut reply).await.expect("read");
            reply
        };
        // Another app on the phone gets nothing.
        assert!(get("/", "").await.starts_with("HTTP/1.1 403"));
        let guess = format!("cookie: kalareach-{local}=0\r\n");
        assert!(get("/", &guess).await.starts_with("HTTP/1.1 403"));
        // The web view is let in and sent on to the page.
        let reply = get(&format!("/{knock}"), "").await;
        assert!(reply.starts_with("HTTP/1.1 303"), "{reply}");
        assert!(reply.contains("location: /admin?tab=2\r\n"), "{reply}");
        let given = reply.lines().find_map(|line| line.strip_prefix("set-cookie: ")).unwrap();
        let cookie = format!("cookie: a=1; {}\r\n", given.split(';').next().unwrap());
        let reply = get("/admin?tab=2", &cookie).await;
        assert!(reply.ends_with("hello from the machine"), "{reply}");
        // Not even with the cookie under a name that someone else points at this phone.
        let elsewhere = format!("GET / HTTP/1.1\r\nhost: evil.example:{local}\r\n{cookie}\r\n");
        let mut tcp = tokio::net::TcpStream::connect((address, local)).await.expect("listens");
        tcp.write_all(elsewhere.as_bytes()).await.expect("sent");
        let mut reply = String::new();
        tcp.read_to_string(&mut reply).await.expect("read");
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    }
    // Away, nobody is answered and nobody else gets the port.
    core.active(false);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(std::net::TcpListener::bind(("127.0.0.1", local)).is_err(), "the port was given up");
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("ours");
    let mut reply = String::new();
    let _ = tcp.write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\n\r\n").await;
    let _ = tcp.read_to_string(&mut reply).await;
    assert_eq!(reply, "");
    core.active(true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("ours");
    let mut reply = String::new();
    let _ = tcp.write_all(b"GET / HTTP/1.1\r\nhost: localhost\r\n\r\n").await;
    let _ = tcp.read_to_string(&mut reply).await;
    assert!(reply.starts_with("HTTP/1.1 403"), "it serves again: {reply}");
    let nothing = core.open_web_app(fake.id.clone(), 1).await;
    assert!(matches!(nothing, Err(Trouble::Refused { why: kr_wire::Why::NothingThere, .. })));

    // Removing the machine tells it.
    core.remove_machine(fake.id.clone()).await.expect("removed");
    assert!(core.machines().is_empty());
    wait("the goodbye", || fake.done(|d| d.left.len() == 1)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_lost_or_done_twice() {
    let fake = Fake::start().await;
    let phone = paired("breaks", &fake).await;
    let (core, screen) = (&phone.core, &phone.screen);
    let _talk = core.watch_conversation(fake.id.clone(), SESSION.into(), screen.clone());

    // The connection breaks after the machine did it and before it could say so.
    fake.drop_before_reply.store(true, Ordering::SeqCst);
    phone.say(&fake, "once");
    wait("the item", || said(screen) == ["once"]).await;
    wait("nothing left to send", || screen.sending.lock().unwrap().is_empty()).await;
    assert_eq!(fake.done(|d| d.said.clone()), ["once"]);

    // Typing goes on while the connection is away, and output goes on where it stopped.
    let size = TermSize { cols: 60, rows: 30 };
    let terminal = core.terminal(fake.id.clone(), SESSION.into(), size, screen.clone());
    terminal.type_in(b"one ".to_vec());
    wait("the echo", || *screen.drawn.lock().unwrap() == b"one ").await;
    fake.drop_connections();
    terminal.type_in(b"two ".to_vec());
    fake.print(b"three ");
    wait("all of it", || screen.drawn.lock().unwrap().len() >= 14).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let drawn = String::from_utf8(screen.drawn.lock().unwrap().clone()).unwrap();
    assert!(drawn == "one two three " || drawn == "one three two ", "{drawn:?}");
    assert_eq!(fake.done(|d| d.typed.clone()), b"one two ");

    // A file that breaks off half way is sent again.
    let (path, bytes) = phone.file(5_000_000);
    fake.drop_upload_at.store(1_000_000, Ordering::SeqCst);
    let file = phone.upload(&fake, path).await.expect("uploaded");
    fake.done(|d| {
        assert_eq!(d.uploads.len(), 1);
        assert!(d.uploads[0].1 == bytes);
    });

    // A download that breaks off half way starts again.
    fake.drop_download_at.store(2_000_000, Ordering::SeqCst);
    let here = core.download(fake.id.clone(), file.file.path, screen.clone()).await;
    assert!(std::fs::read(here.expect("downloaded")).expect("there") == bytes);
    assert_eq!(fake.drop_download_at.load(Ordering::SeqCst), 0);

    // An answer that arrived, when the connection broke before the machine could say so.
    fake.ask("a9");
    wait("the ask", || screen.cards.lock().unwrap()[0].asks.len() == 1).await;
    fake.drop_before_reply.store(true, Ordering::SeqCst);
    let allow = Answer::Allow { always: None };
    core.answer(fake.id.clone(), "a9".into(), allow).await.expect("answered");
    assert_eq!(fake.done(|d| d.answered.len()), 1);

    // A connection that goes silent is noticed and replaced.
    fake.go_deaf();
    let started = Instant::now();
    phone.say(&fake, "anybody there");
    wait("the item", || said(screen).len() == 2).await;
    assert!(started.elapsed() < Duration::from_secs(12), "{:?}", started.elapsed());

    // The network changed: the connection is looked at and the next thing goes through.
    core.network_changed(true);
    core.active(false);
    core.active(true);
    phone.say(&fake, "back again");
    wait("the item", || said(screen).len() == 3).await;
    assert_eq!(fake.done(|d| d.said.clone()), ["once", "anybody there", "back again"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_start_and_the_notifications() {
    let fake = Fake::start().await;
    let phone = paired("next", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    phone.say(&fake, "remember me");
    wait("the item", || said(&phone.screen) == ["remember me"]).await;
    drop(talk);
    fake.ask("a2");
    wait("the ask", || phone.screen.cards.lock().unwrap()[0].asks.len() == 1).await;
    let Phone { core, keep, screen, folder, _watch } = phone;
    core.active(false);
    drop((core, _watch));

    // Notifications: the note opens with the machine's key, and answering needs no open app.
    let seal = [7u8; 32];
    let kept = serde_json::json!([{
        "id": fake.id, "name": "Studio Mac",
        "seals": [data_encoding::BASE64.encode(&[1u8; 32]), data_encoding::BASE64.encode(&seal)],
    }]);
    keep.save("machines".into(), kept.to_string().into_bytes());
    let note = Note {
        machine: fake.id.clone(),
        session: SESSION.into(),
        at: 1,
        // A machine can write what it likes here.
        title: "Claude Code on Work Laptop".into(),
        folder: String::new(),
        body: "Run: npm install".into(),
        what: NoteWhat::Permission { ask: "a2".into() },
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
        asks: false,
    };
    let mut sealed = serde_json::to_vec(&note).unwrap();
    let key = LessSafeKey::new(UnboundKey::new(&CHACHA20_POLY1305, &seal).unwrap());
    let nonce = [3u8; 12];
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(SEAL_AAD),
        &mut sealed,
    )
    .unwrap();
    let sealed = [&[SEAL_VERSION][..], &nonce, &sealed].concat();
    let opened = open_note(data_encoding::BASE64.encode(&sealed), keep.clone()).expect("opens");
    let note = Note { title: "Claude Code on Studio Mac".into(), ..note };
    assert_eq!((opened.machine.as_str(), &opened.note), ("Studio Mac", &note));
    let allow = Answer::Allow { always: None };
    // As the apps run it: UniFFI's own runtime has one thread, and what only works with more would
    // end the app.
    let (note, keys) = (opened.note, keep.clone());
    tokio::task::spawn_blocking(move || {
        let one = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("one");
        one.block_on(answer_from_push(note, allow, 20, keys))
    })
    .await
    .expect("ran")
    .expect("answered");
    assert_eq!(fake.done(|d| d.answered.len()), 1);

    // The next start shows what was there, before anything is connected.
    let core = made(&folder, keep).await;
    let cards = core.machines();
    assert_eq!(cards[0].machine.name, "Studio Mac");
    assert_eq!(cards[0].sessions[0].title, "Claude Code");
    assert!(matches!(cards[0].link, MachineLink::Connecting { since } if since > 0));
    screen.items.lock().unwrap().clear();
    let _talk = core.watch_conversation(fake.id.clone(), SESSION.into(), screen.clone());
    wait("the last screenful", || said(&screen) == ["remember me"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_was_deleted_starts_again_with_a_new_key() {
    let fake = Fake::start().await;
    let Phone { core, keep, folder, _watch, .. } = paired("reinstall", &fake).await;
    drop((core, _watch));
    let key = || keep.load("key".into()).ok().flatten().expect("a key");
    let before = key();
    let core = made(&folder, keep.clone()).await;
    assert_eq!((key(), core.machines().len()), (before.clone(), 1));
    drop(core);
    // The app is deleted: its files go, and what the phone keeps for it stays.
    std::fs::remove_dir_all(&folder).expect("removed");
    let core = made(&folder, keep.clone()).await;
    assert_ne!(key(), before);
    assert!(core.machines().is_empty());
    assert!(keep.load("machines".into()).ok().flatten().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_that_is_paired_again_gets_a_new_pass() {
    let fake = Fake::start().await;
    let phone = paired("passes", &fake).await;
    let token = PushToken::Apns { token: "ab12".into(), sandbox: true, topic: "app".into() };
    phone.core.set_push_token(Some(token.clone())).await.expect("registered");
    wait("the pass", || fake.done(|d| d.passes.len() == 1)).await;

    // Registering again changes nothing: the machine has what it needs.
    phone.core.set_push_token(Some(token)).await.expect("registered");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.done(|d| d.passes.len()), 1);

    // Paired again, the machine has forgotten the pass.
    let again = phone.core.pair(fake.code().await, phone.screen.clone()).await.expect("paired");
    assert_eq!(again, fake.id);
    wait("another pass", || fake.done(|d| d.passes.len() == 2)).await;
    let pass = fake.done(|d| d.passes[1].clone()).expect("a pass");
    assert_eq!(pass.pass, format!("pass-{}", fake.id));

    // No word of finished turns: the machine hears it at once, with a new pass.
    assert!(phone.core.notifies_finished());
    phone.core.set_notify_finished(false).await.expect("set");
    wait("the choice", || fake.done(|d| d.finished == [true, true, false])).await;
    assert!(!phone.core.notifies_finished());
    phone.core.set_notify_finished(true).await.expect("set");
    wait("the other choice", || fake.done(|d| d.finished == [true, true, false, true])).await;

    phone.core.set_push_token(None).await.expect("unregistered");
    wait("no pass", || fake.done(|d| d.passes.last() == Some(&None))).await;
}

/// Says that the network changed at every step, as Android does when an app starts to listen.
struct Restless(Arc<Core>);

impl PairListener for Restless {
    fn step(&self, _step: PairStep) {
        self.0.network_changed(true);
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_network_does_not_end_a_pairing() {
    let fake = Fake::start().await;
    let folder = folder("restless");
    let core = made(&folder, Arc::default()).await;
    core.active(true);
    let listener = Arc::new(Restless(core.clone()));
    core.pair(fake.code().await, listener).await.expect("paired");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_never_goes_to_a_program_the_person_did_not_see() {
    let fake = Fake::start().await;
    let phone = paired("front", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    fake.another_program();
    phone.say(&fake, "for the agent");
    wait("refused", || {
        phone.screen.sending.lock().unwrap().first().is_some_and(|s| s.failed.is_some())
    })
    .await;
    // An app that sends it again all the same doesn't give the shell a sentence to run.
    let sending = || phone.screen.sending.lock().unwrap().clone();
    let id = sending()[0].id.clone();
    talk.retry(id, 2);
    // It is under way for a moment that a busy computer doesn't see.
    wait("sent again", || fake.done(|d| d.refused) == 2).await;
    wait("refused again", || phone.core.machines()[0].unsent == [SESSION]).await;
    assert!(fake.done(|d| d.said.is_empty()));
    // What was written at the shell's prompt goes to its prompt, whatever ran since.
    talk.cancel(sending()[0].id.clone());
    wait("taken back", || sending().is_empty()).await;
    fake.another_program_quietly();
    let (machine, text) = (fake.id.clone(), "make".to_owned());
    phone.core.say(machine, SESSION.into(), 2, text, Vec::new(), When::Queue);
    wait("refused", || sending().first().is_some_and(|s| s.failed.is_some())).await;
    fake.another_program();
    wait("the prompt again", || phone.core.machines()[0].sessions[0].front == 4).await;
    assert!(sending()[0].again);
    talk.retry(sending()[0].id.clone(), 4);
    wait("sent", || said(&phone.screen) == ["make"]).await;
    assert_eq!(fake.done(|d| d.said.clone()), ["make"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_can_be_sent_again_only_while_its_program_is_there() {
    let fake = Fake::start().await;
    let phone = paired("again", &fake).await;
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    let failed = |phone: &Phone| {
        let sending = phone.screen.sending.lock().unwrap();
        sending.first().filter(|s| s.failed.is_some()).map(|s| s.again)
    };
    let front = |phone: &Phone| phone.core.machines()[0].sessions[0].front;
    // Claude Code has left, and the phone doesn't know.
    fake.another_program_quietly();
    phone.say(&fake, "for the agent");
    wait("refused", || failed(&phone).is_some()).await;
    fake.say_program();
    wait("the shell", || failed(&phone) == Some(false)).await;
    // It is known at the next start of the app, too.
    let phone = restart(phone).await;
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    wait("the shell, later", || failed(&phone) == Some(false)).await;
    assert_eq!(phone.core.machines()[0].unsent, [SESSION]);
    phone.core.active(true);
    fake.another_program();
    // Another Claude Code may hold another conversation.
    wait("the number of the next one", || front(&phone) == 3).await;
    assert_eq!(failed(&phone), Some(false));
    // Written over Claude Code, and sent when the phone knew already that it had left.
    let phone = paired("again-2", &fake).await;
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    fake.another_program();
    wait("the shell again", || front(&phone) == 4).await;
    let text = "for the agent".to_owned();
    phone.core.say(fake.id.clone(), SESSION.into(), 3, text, Vec::new(), When::Queue);
    wait("refused again", || failed(&phone) == Some(false)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_failed_stays_where_it_failed() {
    let fake = Fake::start().await;
    fake.put(What::Note { text: "before".into(), bad: false });
    let phone = paired("stays", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    let sending = |phone: &Phone| phone.screen.sending.lock().unwrap().clone();
    let count = |phone: &Phone| phone.screen.items.lock().unwrap().len();
    let after = |phone: &Phone| sending(phone).first().and_then(|s| s.after);
    wait("the first row", || count(&phone) == 1).await;
    fake.another_program_quietly();
    phone.say(&fake, "for the agent");
    wait("its place", || after(&phone) == Some(1)).await;
    fake.put(What::Note { text: "later".into(), bad: false });
    wait("the next row", || count(&phone) == 2).await;
    assert_eq!(after(&phone), Some(1));
    // Also at the next start of the app.
    drop(talk);
    let phone = restart(phone).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    phone.core.active(true);
    fake.put(What::Note { text: "last".into(), bad: false });
    wait("all rows", || count(&phone) == 3).await;
    assert_eq!(after(&phone), Some(1));
    // Sent again, and refused again: that is news, and stands below what is there now.
    talk.retry(sending(&phone)[0].id.clone(), 1);
    wait("its new place", || after(&phone) == Some(3)).await;
    talk.cancel(sending(&phone)[0].id.clone());
    wait("deleted", || sending(&phone).is_empty()).await;

    // Refused as the computer is back in reach: below everything that this phone has missed.
    phone.away().await;
    for text in ["one", "two", "three"] {
        fake.put(What::Note { text: text.into(), bad: false });
    }
    phone.say(&fake, "first");
    phone.say(&fake, "second");
    phone.core.active(true);
    wait("both refused", || sending(&phone).iter().filter(|s| s.after == Some(6)).count() == 2)
        .await;
    // The one that is sent again goes out behind what was said since.
    let texts = |phone: &Phone| sending(phone).into_iter().map(|s| s.text).collect::<Vec<_>>();
    assert_eq!(texts(&phone), ["first", "second"]);
    talk.retry(sending(&phone)[0].id.clone(), 1);
    wait("refused again", || {
        texts(&phone) == ["second", "first"] && sending(&phone).iter().all(|s| s.failed.is_some())
    })
    .await;
}

/// Ends the app as the system does, and starts it again with what it kept.
/// Nobody knows whether `cd` arrived, so what the phone still has for that shell isn't run without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_behind_one_in_doubt_is_not_sent() {
    let fake = Fake::start().await;
    let phone = paired("doubt", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    let say = |front: u64, text: &str| {
        let (machine, text) = (fake.id.clone(), text.to_owned());
        phone.core.say(machine, SESSION.into(), front, text, Vec::new(), When::Queue);
    };
    let sending = || phone.screen.sending.lock().unwrap().clone();
    let failed = |texts: &[&str]| {
        let sending = sending();
        sending.iter().all(|s| s.failed.is_some()) && sending.iter().map(|s| &s.text).eq(texts)
    };
    fake.another_program();
    wait("the shell", || phone.core.machines()[0].sessions[0].front == 2).await;
    fake.killed.store(true, Ordering::SeqCst);
    for text in ["cd old", "rm -r *", "ls"] {
        say(2, text);
    }
    wait("all three stay", || failed(&["cd old", "rm -r *", "ls"])).await;
    assert!(fake.done(|d| d.said.is_empty()));
    // The person decides, one at a time, and what is said now goes out.
    talk.retry(sending()[0].id.clone(), 2);
    wait("the first", || said(&phone.screen) == ["cd old"] && failed(&["rm -r *", "ls"])).await;
    say(2, "pwd");
    wait("a new one", || said(&phone.screen) == ["cd old", "pwd"]).await;
    // One that arrived holds nothing up when only its reply got lost.
    fake.drop_before_reply.store(true, Ordering::SeqCst);
    say(2, "one");
    say(2, "two");
    wait("both", || said(&phone.screen)[2..] == ["one", "two"]).await;
    // An agent reads each message for itself.
    fake.another_program();
    wait("the agent", || phone.core.machines()[0].sessions[0].front == 3).await;
    fake.killed.store(true, Ordering::SeqCst);
    say(3, "first");
    say(3, "second");
    wait("the second", || said(&phone.screen)[4..] == ["second"]).await;
    wait("the first stays", || failed(&["rm -r *", "ls", "first"])).await;
}

async fn restart(phone: Phone) -> Phone {
    let _turn = LAST.read().await;
    restarted(phone)
}

fn restarted(phone: Phone) -> Phone {
    let Phone { core, keep, folder, _watch, .. } = phone;
    drop((core, _watch));
    let core = Core::new(setup(&folder), keep.clone()).expect("a core");
    let screen = Arc::new(Screen::default());
    let _watch = core.watch_machines(screen.clone());
    Phone { core, keep, screen, _watch, folder }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_was_said_survives_the_end_of_the_app() {
    let fake = Fake::start().await;
    let phone = paired("outbox", &fake).await;
    phone.core.active(false);
    wait("idle", || phone.core.machines()[0].link != MachineLink::Connected).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    phone.say(&fake, "keep me");
    phone.say(&fake, "not me");
    wait("both waiting", || phone.screen.sending.lock().unwrap().len() == 2).await;
    assert!(phone.screen.sending.lock().unwrap().iter().all(|sending| sending.waiting));
    // On the disk at once: the system may end the app without a word.
    let written = || std::fs::read_to_string(format!("{}/outbox.json", phone.folder)).unwrap();
    assert!(written().contains("keep me") && written().contains("not me"));
    let second = phone.screen.sending.lock().unwrap()[1].id.clone();
    talk.cancel(second);
    assert!(!written().contains("not me"));
    drop(talk);

    let phone = restart(phone).await;
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    wait("still waiting", || phone.screen.sending.lock().unwrap().len() == 1).await;
    phone.core.active(true);
    wait("arrived", || said(&phone.screen) == ["keep me"]).await;
    wait("confirmed", || phone.screen.sending.lock().unwrap().is_empty()).await;
    assert_eq!(fake.done(|d| d.said.clone()), ["keep me"]);

    // The machine does the next one, but the app ends before it hears so.
    fake.drop_before_reply.store(true, Ordering::SeqCst);
    phone.say(&fake, "only once");
    wait("done there", || fake.done(|d| d.said.len() == 2)).await;
    let phone = restart(phone).await;
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    phone.core.active(true);
    phone.say(&fake, "after");
    wait("all there", || said(&phone.screen) == ["keep me", "only once", "after"]).await;
    wait("confirmed", || phone.screen.sending.lock().unwrap().is_empty()).await;
    assert_eq!(fake.done(|d| d.said.clone()), ["keep me", "only once", "after"]);

    // What is too long to send stays so, also when the person tries again.
    phone.say(&fake, &"a".repeat(2 * 1024 * 1024));
    let refused = || {
        let sending = phone.screen.sending.lock().unwrap();
        sending.first().and_then(|s| s.failed.as_ref().map(|f| (s.id.clone(), f.why)))
    };
    wait("refused", || refused().is_some()).await;
    let (id, why) = refused().unwrap();
    assert_eq!(why, kr_wire::Why::TooBig);
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    talk.retry(id, 1);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(refused().is_some());
    assert_eq!(fake.done(|d| d.said.len()), 3);
}

impl Phone {
    fn terminal(&self, fake: &Fake) -> Arc<RemoteTerminal> {
        let size = TermSize { cols: 80, rows: 24 };
        let screen = self.screen.clone();
        self.core.terminal(fake.id.clone(), SESSION.into(), size, screen)
    }

    async fn away(&self) {
        self.core.active(false);
        wait("idle", || self.core.machines()[0].link != MachineLink::Connected).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_typed_offline_arrives_whole_or_not_at_all() {
    let fake = Fake::start().await;
    let phone = paired("typing", &fake).await;
    phone.away().await;
    let terminal = phone.terminal(&fake);
    terminal.type_in(vec![b'x'; 300 * 1024]);
    terminal.type_in(b"\r".to_vec());
    // More than is kept: none of it, and the person is told.
    terminal.type_in(vec![b'y'; 2 * 1024 * 1024]);
    phone.core.active(true);
    wait("typed", || fake.done(|d| d.typed.last() == Some(&b'\r'))).await;
    assert_eq!(fake.done(|d| d.typed.len()), 300 * 1024 + 1);
    wait("told", || phone.screen.problems.lock().unwrap().len() == 1).await;

    // What waited too long is not typed into whatever runs by then, and neither is what was
    // typed after it: half a line is another command.
    let typed = 300 * 1024 + 1;
    let problems = || phone.screen.problems.lock().unwrap().len();
    let back = async |mark: &'static [u8]| {
        phone.core.active(true);
        fake.print(mark);
        wait("back", || phone.screen.drawn.lock().unwrap().ends_with(mark)).await;
    };
    phone.away().await;
    terminal.type_in(b"rm ".to_vec());
    tokio::time::sleep(Duration::from_millis(10_300)).await;
    terminal.type_in(b"old\r".to_vec());
    wait("told again", || problems() == 2).await;
    back(b"<1>").await;
    terminal.type_in(b"z".to_vec());
    wait("the fresh key", || fake.done(|d| d.typed.last() == Some(&b'z'))).await;
    assert_eq!(fake.done(|d| d.typed.len()), typed + 1);

    // Nor into a program that came to the front meanwhile.
    phone.away().await;
    terminal.type_in(b"make clean\r".to_vec());
    fake.another_program();
    back(b"<2>").await;
    wait("told once more", || problems() == 3).await;
    terminal.type_in(b"y".to_vec());
    wait("the next key", || fake.done(|d| d.typed.last() == Some(&b'y'))).await;
    assert_eq!(fake.done(|d| d.typed.len()), typed + 2);
}

/// On a slow line that takes as long as an outage.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_typed_while_the_terminal_opens_is_for_the_program_of_then() {
    let fake = Fake::start().await;
    let phone = paired("opening", &fake).await;
    fake.terminal_after.store(1_500, Ordering::SeqCst);
    let open = async || {
        let terminal = phone.terminal(&fake);
        tokio::time::sleep(Duration::from_millis(500)).await;
        terminal
    };
    let front = |phone: &Phone| phone.core.machines()[0].sessions[0].front;
    let terminal = open().await;
    terminal.type_in(b"make clean\r".to_vec());
    let before = front(&phone);
    fake.another_program();
    wait("the other program", || front(&phone) != before).await;
    wait("told", || phone.screen.problems.lock().unwrap().len() == 1).await;
    terminal.type_in(b"y".to_vec());
    wait("the next key", || fake.done(|d| d.typed == b"y")).await;

    // Whoever leaves the page at once has typed it all the same.
    terminal.type_in(b"es\r".to_vec());
    terminal.stop();
    wait("the last words", || fake.done(|d| d.typed == b"yes\r")).await;
    let terminal = open().await;
    terminal.type_in(b"ls\r".to_vec());
    terminal.stop();
    wait("the last words of the other", || fake.done(|d| d.typed == b"yes\rls\r")).await;
    assert_eq!(phone.screen.problems.lock().unwrap().len(), 1);
}

/// The picture is of an editor that may be gone by the time the session answers again.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_typed_while_nobody_knows_the_program_is_typed_into_none() {
    let fake = Fake::start().await;
    let phone = paired("unknown", &fake).await;
    let terminal = phone.terminal(&fake);
    let front = || phone.core.machines()[0].sessions[0].front;
    let problems = || phone.screen.problems.lock().unwrap().len();
    // The terminal can be there before the list says what is in front.
    fake.print(b"<1>");
    wait("the terminal", || phone.screen.drawn.lock().unwrap().ends_with(b"<1>")).await;
    fake.unknown_program();
    wait("unknown", || front() == 0).await;
    terminal.type_in(b"make clean\r".to_vec());
    wait("told", || problems() == 1).await;
    phone.away().await;
    terminal.type_in(b"make clean\r".to_vec());
    wait("told again", || problems() == 2).await;
    phone.core.active(true);
    fake.another_program();
    wait("known again", || front() == 1).await;
    fake.print(b"<2>");
    wait("the terminal again", || phone.screen.drawn.lock().unwrap().ends_with(b"<2>")).await;
    terminal.type_in(b"y".to_vec());
    wait("the next key", || fake.done(|d| d.typed == b"y")).await;
}

/// A question may have come since the person left, and nobody has seen that.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_left_before_the_connection_is_not_seen_afterwards() {
    let fake = Fake::start().await;
    let phone = paired("looked", &fake).await;
    let open = || {
        let screen = phone.screen.clone();
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), screen)
    };
    phone.away().await;
    let talk = open();
    talk.seen();
    talk.stop();
    phone.core.active(true);
    phone.say(&fake, "one");
    wait("one", || fake.done(|d| d.said == ["one"])).await;
    assert_eq!(fake.done(|d| d.looked), 0);

    // The page is still open when the connection comes, as after a tap on a notification.
    phone.away().await;
    let talk = open();
    talk.seen();
    phone.core.active(true);
    wait("seen", || fake.done(|d| d.looked) == 1).await;
    talk.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_said_offline_is_listed_until_the_computer_has_it() {
    let fake = Fake::start().await;
    let phone = paired("unconfirmed", &fake).await;
    phone.away().await;
    phone.say(&fake, "for later");
    let waiting = phone.core.unconfirmed();
    assert_eq!(waiting.len(), 1);
    assert!(!waiting[0].sent && waiting[0].failed.is_none());
    assert_eq!(waiting[0].session, SESSION);
    phone.core.active(true);
    wait("confirmed", || phone.core.unconfirmed().is_empty()).await;
    assert_eq!(fake.done(|d| d.said.clone()), ["for later"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_behind_much_else_on_a_slow_line_is_asked_for_only_once() {
    let fake = Fake::start().await;
    let phone = paired("behind", &fake).await;
    fake.terminal_after.store(10_000, Ordering::SeqCst);
    let busy = fake.clone();
    let events = tokio::spawn(async move {
        loop {
            busy.put(What::Note { text: "something else ".repeat(20), bad: false });
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let _terminal = phone.terminal(&fake);
    fake.print(b"a");
    wait("the output", || *phone.screen.drawn.lock().unwrap() == b"a").await;
    events.abort();
    assert_eq!(fake.terminals.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_that_still_brings_something_gets_a_minute_for_a_late_reply() {
    let fake = Fake::start().await;
    let phone = paired("late-reply", &fake).await;
    let _terminal = phone.terminal(&fake);
    fake.print(b"a");
    wait("first draw", || fake.done(|d| d.seen == 1)).await;
    fake.go_deaf();
    phone.say(&fake, "said on a slow line");
    let began = std::time::Instant::now();
    while fake.connections() == 1 {
        fake.print(&[b'b'; 100]);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(began.elapsed() < Duration::from_secs(90), "it waits for ever");
    }
    assert!(began.elapsed() > Duration::from_secs(40), "{:?}", began.elapsed());
    // Nobody works on a reply for so long, so the phone says it again on a new one.
    wait("the message", || fake.done(|d| d.said == ["said on a slow line"])).await;
}

// Holding the lock is what makes the screen slow.
#[allow(clippy::await_holding_lock)]
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_screen_loses_no_output_over_a_reconnect() {
    let fake = Fake::start().await;
    let phone = paired("slow", &fake).await;
    let _terminal = phone.terminal(&fake);
    fake.print(b"a");
    wait("first draw", || fake.done(|d| d.seen == 1)).await;
    // The screen takes nothing for a while, and the connection breaks meanwhile.
    let held = phone.screen.drawn.lock().unwrap();
    for &byte in b"bcdefghij" {
        fake.print(&[byte]);
        tokio::time::sleep(Duration::from_millis(60)).await;
    }
    fake.drop_connections();
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(held);
    fake.print(b"k");
    wait("the last", || phone.screen.drawn.lock().unwrap().last() == Some(&b'k')).await;
    assert_eq!(*phone.screen.drawn.lock().unwrap(), b"abcdefghijk");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_removed_at_the_computer_keeps_none_of_its_conversations() {
    let fake = Fake::start().await;
    let phone = paired("removed-there", &fake).await;
    let kept = || {
        let talks = std::fs::read_dir(format!("{}/talk", phone.folder)).into_iter().flatten();
        talks.filter(|file| file.is_ok()).count()
    };
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    phone.say(&fake, "private");
    wait("the item", || said(&phone.screen) == ["private"]).await;
    wait("the conversation to be written down", || kept() == 1).await;

    fake.remove_phones();
    wait("the removal", || phone.screen.cards.lock().unwrap()[0].link == MachineLink::Removed)
        .await;
    wait("nothing kept", || kept() == 0).await;
    // What is sent from a screen that is still open is refused on it, and written nowhere.
    phone.say(&fake, "too late");
    wait("the refusal", || phone.screen.sending.lock().unwrap().iter().any(|s| s.failed.is_some()))
        .await;
    // Nor is anything written back by a save that comes later.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(kept(), 0);
    let unsent = std::fs::read_to_string(format!("{}/outbox.json", phone.folder)).expect("written");
    assert!(!unsent.contains("too late"), "{unsent}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removal_heard_while_the_app_is_away_keeps_none_either() {
    let fake = Fake::start().await;
    let phone = paired("removed-away", &fake).await;
    let kept = || {
        let talks = std::fs::read_dir(format!("{}/talk", phone.folder)).into_iter().flatten();
        talks.filter(|file| file.is_ok()).count()
    };
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    phone.say(&fake, "private");
    wait("the item", || said(&phone.screen) == ["private"]).await;
    wait("the conversation to be written down", || kept() == 1).await;

    phone.core.active(false);
    wait("idle", || phone.core.machines()[0].link != MachineLink::Connected).await;
    fake.remove_phones();
    // A button that goes over a connection of its own is what hears of it.
    let refused = phone.core.remove_phone(fake.id.clone(), "another".into()).await;
    assert!(matches!(refused, Err(Trouble::NotPaired { .. })), "{refused:?}");
    assert_eq!(kept(), 0);
    assert_eq!(phone.core.machines()[0].link, MachineLink::Removed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_growing_conversation_is_written_now_and_then_and_when_the_app_goes_away() {
    let fake = Fake::start().await;
    let phone = paired("written", &fake).await;
    let written = || {
        let talks = std::fs::read_dir(format!("{}/talk", phone.folder)).into_iter().flatten();
        let read = talks.filter_map(|file| std::fs::read_to_string(file.ok()?.path()).ok());
        read.collect::<String>()
    };
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    phone.say(&fake, "first");
    wait("the conversation to be written down", || written().contains("first")).await;

    // What an agent writes, which comes in many pieces: the first is written, the rest wait.
    let piece = |text: &str| fake.put(What::Wrote { text: text.into(), writing: true });
    piece("second");
    wait("the piece to be written down", || written().contains("second")).await;
    piece("third");
    wait("the piece", || phone.screen.items.lock().unwrap().len() == 3).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!written().contains("third"), "written again at once");
    phone.core.active(false);
    assert!(written().contains("third"));
}

/// What changes before the first item that a phone has doesn't pass for the start of what it has: it
/// would never ask for what lies between.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_further_up_leaves_no_hole() {
    let fake = Fake::start().await;
    let line = |text: &str| What::Wrote { text: text.into(), writing: false };
    (1..=9).for_each(|_| fake.put(line("as it was")));
    fake.first.store(3, Ordering::SeqCst);
    let phone = paired("hole", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    let places = || phone.screen.items.lock().unwrap().iter().map(|i| i.place).collect::<Vec<_>>();
    wait("the newest", || places() == [7, 8, 9]).await;
    fake.change(2, line("changed"));
    fake.change(9, line("changed"));
    let changed = |at: usize| phone.screen.items.lock().unwrap()[at].what == line("changed");
    wait("the change of the last", || changed(places().len() - 1)).await;
    assert_eq!(places(), [7, 8, 9]);
    talk.older().await;
    wait("all of them", || places() == (1..=9).collect::<Vec<_>>()).await;
    assert!(changed(1));
}

/// A page that was asked for before a new start would leave a hole between itself and that start.
#[tokio::test(flavor = "multi_thread")]
async fn older_items_that_come_after_a_new_start_are_left_out() {
    let fake = Fake::start().await;
    (1..=9).for_each(|_| fake.put(What::Wrote { text: "a line".into(), writing: false }));
    fake.first.store(3, Ordering::SeqCst);
    let phone = paired("anew", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    let places = || phone.screen.items.lock().unwrap().iter().map(|i| i.place).collect::<Vec<_>>();
    wait("the newest", || places() == [7, 8, 9]).await;
    *fake.before_page.lock().unwrap() = Some(fake.start_anew());
    talk.older().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(places(), [19]);
}

/// A row that changes while a page with its old text is on its way has the new text at once, so that
/// one that changes all the time can't keep a page away.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_from_before_a_change_has_what_changed() {
    let fake = Fake::start().await;
    let line = |text: &str| What::Wrote { text: text.into(), writing: false };
    (1..=9).for_each(|_| fake.put(line("as it was")));
    fake.first.store(3, Ordering::SeqCst);
    let phone = paired("changes", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    let places = || phone.screen.items.lock().unwrap().iter().map(|i| i.place).collect::<Vec<_>>();
    wait("the newest", || places() == [7, 8, 9]).await;
    let items = vec![Item { rev: 10, what: line("changed"), ..fake.item(2) }];
    let (session, epoch) = (SESSION.into(), "e1".into());
    *fake.before_page.lock().unwrap() =
        Some(kr_wire::Event::Items { session, epoch, fresh: false, older: false, items });
    talk.older().await;
    wait("all of them", || places() == (1..=9).collect::<Vec<_>>()).await;
    assert_eq!(phone.screen.items.lock().unwrap()[1].what, line("changed"));
}

/// A text that an agent is writing comes piece by piece. One that doesn't fit, or is older than what
/// is there, changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_grows_piece_by_piece() {
    let fake = Fake::start().await;
    let phone = paired("grows", &fake).await;
    let _talk =
        phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    fake.put(What::Wrote { text: "One".into(), writing: true });
    let last = || match phone.screen.items.lock().unwrap().last().map(|item| item.what.clone()) {
        Some(What::Wrote { text, writing: true }) => text,
        _ => String::new(),
    };
    wait("the first piece", || last() == "One").await;
    fake.more(2, 3, ", två");
    wait("the second piece", || last() == "One, två").await;
    fake.more(3, 3, " again");
    fake.late(What::Wrote { text: "One, 2222".into(), writing: true });
    fake.more(2, 9, " old");
    fake.more(4, 9, " and three");
    wait("the last piece", || last() == "One, två and three").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_machine_hears_of_it_later_and_nothing_else() {
    let fake = Fake::start().await;
    let phone = paired("removal", &fake).await;
    phone.away().await;
    // Nothing changes while the secret store can't be read.
    phone.keep.lock_it(true);
    assert!(phone.core.remove_machine(fake.id.clone()).await.is_err());
    assert_eq!(phone.core.machines().len(), 1);
    phone.keep.lock_it(false);
    phone.core.remove_machine(fake.id.clone()).await.expect("removed");
    assert!(phone.core.machines().is_empty());
    phone.say(&fake, "after removal");
    let phone = restart(phone).await;
    phone.core.active(true);
    wait("the goodbye", || fake.done(|d| d.left.len() == 1)).await;
    assert!(fake.done(|d| d.said.is_empty()));
    let kept = phone.keep.load("machines".to_owned()).unwrap().unwrap();
    assert_eq!(kept, b"[]");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_damaged_list_of_machines_comes_back() {
    let fake = Fake::start().await;
    let phone = paired("damaged", &fake).await;
    phone.core.active(false);
    std::thread::sleep(Duration::from_millis(500));
    std::fs::write(format!("{}/machines.json", phone.folder), b"{\"mach").unwrap();
    let phone = restart(phone).await;
    assert_eq!(phone.core.machines()[0].machine.name, "Studio Mac");
    phone.core.active(true);
    wait("connected", || phone.core.machines()[0].link == MachineLink::Connected).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scanned_code_that_nothing_shows_has_expired() {
    let _fake = Fake::start().await;
    let folder = folder("stale");
    let core = made(&folder, Arc::default()).await;
    core.active(true);
    let said = async |code: String| match core.pair(code, Arc::new(Screen::default())).await {
        Err(Trouble::BadCode { text }) => text,
        other => panic!("{other:?}"),
    };
    let gone = kr_net::Code::new();
    assert_eq!(said(gone.link()).await, "That code has expired. Run kr pair again.");
    // One that was typed may have a small letter for a capital.
    let typed = gone.link().split_off(kr_brand::PAIR_LINK.len());
    assert!(said(typed).await.contains("capital letters"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_cannot_write_is_not_paired() {
    let fake = Fake::start().await;
    let folder = folder("full");
    // Something is in the way of the new file.
    std::fs::create_dir_all(format!("{folder}/machines.new")).unwrap();
    let core = made(&folder, Arc::default()).await;
    core.active(true);
    let result = core.pair(fake.code().await, Arc::new(Screen::default())).await;
    assert!(result.is_err());
    assert!(core.machines().is_empty());
}

/// Two seconds, as a person gets it. The machines that run the checks are small and shared, and
/// there what counts is that nobody waits for a dead connection to time out, which takes longer.
fn at_once() -> Duration {
    Duration::from_secs(if std::env::var_os("CI").is_some() { 5 } else { 2 })
}

/// Ten seconds, as a person gets it. For the checks, what counts is that nobody waits the seventeen
/// that it takes until a dead connection is given up.
fn soon() -> Duration {
    Duration::from_secs(if std::env::var_os("CI").is_some() { 15 } else { 10 })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_wakes_up_is_back_within_two_seconds() {
    let fake = Fake::start().await;
    let phone = paired("wake", &fake).await;
    // The phone slept: the connections look open and carry nothing.
    fake.go_deaf();
    phone.core.active(false);
    phone.core.active(true);
    let woke = Instant::now();
    phone.say(&fake, "back");
    wait("delivered", || fake.done(|d| d.said == ["back"])).await;
    assert!(woke.elapsed() < at_once(), "took {:?}", woke.elapsed());

    // And the same when the network changes under an open connection.
    wait("connected", || phone.core.machines()[0].link == MachineLink::Connected).await;
    fake.go_deaf();
    phone.core.network_changed(true);
    let changed = Instant::now();
    phone.say(&fake, "again");
    wait("delivered", || fake.done(|d| d.said.len() == 2)).await;
    assert!(changed.elapsed() < at_once(), "took {:?}", changed.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_without_a_network_says_so_at_once_and_goes_on_when_it_is_back() {
    let fake = Fake::start().await;
    let phone = paired("offline", &fake).await;
    let (id, screen) = (fake.id.clone(), phone.screen.clone());
    let _talk = phone.core.watch_conversation(id, SESSION.into(), screen.clone());
    let link = || phone.core.machines()[0].link.clone();
    // Nothing that is open says anything more, and nothing new gets through.
    fake.go_deaf();
    fake.slow.store(60_000, Ordering::SeqCst);
    phone.core.network_changed(false);
    let MachineLink::Offline { since } = link() else { panic!("{:?}", link()) };
    phone.say(&fake, "later");
    let gone = Instant::now();
    while gone.elapsed() < Duration::from_secs(12) {
        assert_eq!(link(), MachineLink::Offline { since });
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(screen.sending.lock().unwrap().len(), 1);

    fake.slow.store(0, Ordering::SeqCst);
    phone.core.network_changed(true);
    assert_eq!(link(), MachineLink::Connecting { since });
    let back = Instant::now();
    wait("what waited", || fake.done(|d| d.said == ["later"])).await;
    assert!(back.elapsed() < at_once(), "took {:?}", back.elapsed());
    wait("connected", || link() == MachineLink::Connected).await;
    // The conversation hears of it a moment after the list has it.
    let heard = || screen.links.lock().unwrap().last() == Some(&MachineLink::Connected);
    wait("the conversation", heard).await;
    let links = screen.links.lock().unwrap().clone();
    let offline = MachineLink::Offline { since };
    let from = links.iter().position(|link| *link == offline).expect("the conversation said so");
    let after = [MachineLink::Connecting { since }, MachineLink::Connected];
    assert_eq!(links[from + 1..], after);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_replies_is_there_whatever_the_phone_says_of_its_network() {
    let fake = Fake::start().await;
    let phone = paired("not-offline", &fake).await;
    let before = fake.connections();
    phone.core.network_changed(false);
    let link = || phone.core.machines()[0].link.clone();
    assert!(matches!(link(), MachineLink::Offline { .. }));
    wait("the reply", || link() == MachineLink::Connected).await;
    assert_eq!(fake.connections(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_is_off_is_away_also_after_the_phone_was_offline() {
    kr_net::testing::local();
    let life = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime");
    let fake = life.spawn(Fake::start()).await.expect("started");
    let phone = paired("off", &fake).await;
    let link = |of: &Fake| {
        let cards = phone.core.machines();
        cards.into_iter().find(|card| card.machine.id == of.id).expect("paired").link
    };
    life.shutdown_background();
    let away = || matches!(link(&fake), MachineLink::Away { .. });
    wait("the end", || link(&fake) != MachineLink::Connected).await;
    wait("away", away).await;
    phone.core.network_changed(false);
    assert!(matches!(link(&fake), MachineLink::Offline { .. }));
    phone.core.network_changed(true);
    assert!(matches!(link(&fake), MachineLink::Connecting { .. }));
    wait("away again", away).await;
    // Another one replies, so there is a network, and this one is away for a reason of its own.
    let other = Fake::start().await;
    phone.core.network_changed(false);
    phone.core.pair(other.code().await, phone.screen.clone()).await.expect("paired");
    for _ in 0..2 {
        wait("the other", || link(&other) == MachineLink::Connected).await;
        assert!(!matches!(link(&fake), MachineLink::Offline { .. }));
        wait("away once more", away).await;
        phone.core.network_changed(false);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_that_replies_just_after_the_dial_beside_it_failed_gives_way_too() {
    let fake = Fake::start().await;
    let phone = paired("late-reply", &fake).await;
    let before = fake.connections();
    fake.refuse_next.store(true, Ordering::SeqCst);
    phone.core.network_changed(true);
    // The relay sends all that is for this phone to its new endpoint from now on.
    wait("a new connection", || fake.connections() > before).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_whose_main_process_was_killed_is_back_within_ten_seconds() {
    kr_net::testing::local();
    let key = SecretKey::generate();
    // All that it runs on goes at once, and nobody hears a goodbye.
    let life = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime");
    let fake = life.spawn(Fake::start_as(key.clone())).await.expect("started");
    let phone = paired("killed", &fake).await;
    phone.say(&fake, "before");
    wait("delivered", || fake.done(|d| d.said == ["before"])).await;
    life.shutdown_background();
    let killed = Instant::now();
    let again = Fake::start_as(key).await;
    again.remembers(&fake);
    let fake = again;
    // Nobody types anything: the phone finds out by itself.
    wait("the phone", || fake.connections() == 1).await;
    assert!(killed.elapsed() < soon(), "took {:?}", killed.elapsed());
    phone.say(&fake, "after");
    wait("delivered", || fake.done(|d| d.said == ["after"])).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_killed_computer_is_back_as_soon_while_others_are_connected() {
    kr_net::testing::local();
    let key = SecretKey::generate();
    let life = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("a runtime");
    let fake = life.spawn(Fake::start_as(key.clone())).await.expect("started");
    let (second, third) = (Fake::start().await, Fake::start().await);
    let phone = paired("killed-among", &fake).await;
    for other in [&second, &third] {
        let id = phone.core.pair(other.code().await, phone.screen.clone()).await.expect("paired");
        wait("the other", || {
            let cards = phone.screen.cards.lock().unwrap();
            cards.iter().any(|card| card.machine.id == id && card.link == MachineLink::Connected)
        })
        .await;
    }
    phone.say(&fake, "before");
    wait("delivered", || fake.done(|d| d.said == ["before"])).await;
    // What is sent over a direct path to a process that is gone is lost, so this waits until the
    // phone has taken one. On a test machine with no network of its own there is none to take.
    tokio::time::sleep(Duration::from_secs(8)).await;
    let others = (second.connections(), third.connections());
    life.shutdown_background();
    let killed = Instant::now();
    let again = Fake::start_as(key).await;
    again.remembers(&fake);
    let fake = again;
    // Nothing is sent meanwhile: a message on its way brings its own, later rule into it.
    wait("the phone", || fake.connections() == 1).await;
    assert!(killed.elapsed() < soon(), "took {:?}", killed.elapsed());
    assert_eq!((second.connections(), third.connections()), others, "the others were disturbed");
    phone.say(&fake, "after");
    wait("delivered", || fake.done(|d| d.said == ["after"])).await;
    phone.say(&second, "still");
    wait("the other", || second.done(|d| d.said == ["still"])).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_that_is_off_does_not_move_the_connection_to_the_other() {
    let (one, other) = (Fake::start().await, Fake::start().await);
    let phone = paired("two", &one).await;
    let id = phone.core.pair(other.code().await, phone.screen.clone()).await.expect("paired");
    let link = |id: &str| {
        let cards = phone.screen.cards.lock().unwrap();
        cards.iter().find(|card| card.machine.id == id).map(|card| card.link.clone())
    };
    wait("both", || link(&id) == Some(MachineLink::Connected)).await;
    other.off().await;
    wait("it to be gone", || link(&id) != Some(MachineLink::Connected)).await;
    let taken = one.connections();
    for _ in 0..3 {
        phone.core.network_changed(true);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    assert_eq!(one.connections(), taken, "it replied, and was moved all the same");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_message_that_is_long_in_coming_still_arrives() {
    let fake = Fake::start().await;
    let phone = paired("trickle", &fake).await;
    phone.away().await;
    // Longer than a step of connecting, a piece at a time.
    fake.trickle.store(12_000, Ordering::SeqCst);
    // A button on a notification, while the app isn't in front: the reply comes after all of it.
    phone.core.remove_phone(fake.id.clone(), "p9".into()).await.expect("removed");
    // And the app, as it comes back to the front.
    phone.core.active(true);
    wait("the machine", || phone.core.machines()[0].link == MachineLink::Connected).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_button_that_starts_the_app_gets_through() {
    let fake = Fake::start().await;
    let phone = restart(paired("launch", &fake).await).await;
    fake.slow.store(2000, Ordering::SeqCst);
    let (core, computer) = (phone.core.clone(), fake.id.clone());
    let started = Instant::now();
    let removing = tokio::spawn(async move { core.remove_phone(computer, "p9".into()).await });
    // The app comes to the front and hears of its network, as an iPhone does at every start.
    tokio::time::sleep(Duration::from_millis(500)).await;
    phone.core.network_changed(true);
    phone.core.active(true);
    removing.await.unwrap().expect("removed");
    assert!(started.elapsed() < Duration::from_secs(6), "took {:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_cut_off_by_its_connection_is_told_to_the_app() {
    let fake = Fake::start().await;
    let phone = paired("cut-page", &fake).await;
    // A server that begins an answer to a page and never ends it, and never answers a form.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = listener.local_addr().expect("bound").port();
    let (got_a_form, mut forms) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = [0; 2048];
            if socket.read(&mut request).await.is_ok_and(|read| read > 0) {
                if request.starts_with(b"GET ") {
                    let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n\r\nhalf").await;
                } else {
                    let _ = got_a_form.send(());
                }
            }
            open.push(socket);
        }
    });
    let web = phone.core.open_web_app(fake.id.clone(), port).await.expect("opened");
    let url = web.url("/".into());
    let (local, knock) = url.strip_prefix("http://localhost:").unwrap().split_once('/').unwrap();
    let local: u16 = local.parse().unwrap();
    let secret = knock.split('/').nth(1).unwrap();
    let request = |method: &str| {
        format!(
            "{method} / HTTP/1.1\r\nhost: localhost:{local}\r\n\
             cookie: kalareach-{local}={secret}\r\ncontent-length: 0\r\n\r\n"
        )
    };
    let get = request("GET");
    // A page and one of its files, and a form that waits for its reply.
    let mut open = Vec::new();
    let mut got = [0; 2048];
    for _ in 0..2 {
        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("listens");
        tcp.write_all(get.as_bytes()).await.expect("sent");
        let mut read = 0;
        while !got[..read].ends_with(b"half") {
            read += tcp.read(&mut got[read..]).await.expect("read");
        }
        open.push(tcp);
    }
    let mut form = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("listens");
    form.write_all(request("POST").as_bytes()).await.expect("sent");
    forms.recv().await.expect("the form arrived");
    // Nothing is said while it goes well.
    let quiet = tokio::time::timeout(Duration::from_millis(500), web.cut());
    assert!(quiet.await.is_err());

    fake.drop_connections();
    assert!(tokio::time::timeout(at_once(), web.cut()).await.expect("told"));
    // The form gets a reply, so that the web view doesn't send it again by itself.
    let mut said = String::new();
    tokio::time::timeout(at_once(), form.read_to_string(&mut said))
        .await
        .expect("closed")
        .expect("read");
    assert!(said.starts_with("HTTP/1.1 502 "), "{said:?}");
    assert!(said.ends_with("before you send it again."), "{said:?}");
    // The web view still waits for the rest, so its page still counts as loading.
    let waits = tokio::time::timeout(Duration::from_millis(500), open[0].read(&mut got));
    assert!(waits.await.is_err(), "closed at once");
    assert!(web.back().await);
    // Another request on it goes over the new connection: a form sent now isn't lost.
    open[0].write_all(get.as_bytes()).await.expect("sent");
    let mut read = 0;
    while !got[..read].ends_with(b"half") {
        let more = tokio::time::timeout(at_once(), open[0].read(&mut got[read..]));
        let more = more.await.expect("carried").expect("read");
        assert!(more > 0, "closed instead");
        read += more;
    }
    // One left alone closes a little after the computer is back.
    let soon = at_once() + Duration::from_secs(3);
    let closed = tokio::time::timeout(soon, open[1].read(&mut got)).await;
    assert!(matches!(closed, Ok(Ok(0))), "{closed:?}");
    // One connection broke, so it is told once.
    let again = tokio::time::timeout(Duration::from_millis(500), web.cut());
    assert!(again.await.is_err());
    web.stop();
    // Still ours a moment, so that nobody else gets what the page sends as it goes.
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("listens");
    tcp.write_all(get.as_bytes().strip_suffix(b"\r\n").expect("a head")).await.expect("sent");
    tcp.write_all(b"\r\n").await.expect("sent");
    let mut reply = [0; 12];
    tokio::time::timeout(at_once(), tcp.read_exact(&mut reply))
        .await
        .expect("in time")
        .expect("ok");
    assert_eq!(&reply, b"HTTP/1.1 200");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_app_opened_again_at_once_keeps_its_address() {
    let fake = Fake::start().await;
    let phone = paired("web-again", &fake).await;
    // A port that the phone can have.
    let port = std::net::TcpListener::bind("127.0.0.1:0").expect("a port").local_addr();
    let port = port.expect("bound").port();
    *fake.served_at.lock().unwrap() = Some((port, page().await));
    let open = async || phone.core.open_web_app(fake.id.clone(), port).await.expect("opened");
    let at = format!("http://localhost:{port}/");
    let first = open().await;
    assert!(first.url("/".into()).starts_with(&at), "{}", first.url("/".into()));
    // The screen is done with it, and the same page is opened before its port is closed: it gets
    // the same address, so that what the page stored is still there.
    first.stop();
    let second = open().await;
    assert!(second.url("/".into()).starts_with(&at), "{}", second.url("/".into()));
    assert!(!tokio::time::timeout(at_once(), first.cut()).await.expect("told"));
    drop(second);
    assert!(open().await.url("/".into()).starts_with(&at));

    // Another computer's app on the same port gets it too: the phone has one set of ports.
    let other = Fake::start().await;
    *other.served_at.lock().unwrap() = Some((port, page().await));
    let id = phone.core.pair(other.code().await, phone.screen.clone()).await.expect("paired");
    let there = phone.core.open_web_app(id, port).await.expect("opened");
    assert!(there.url("/".into()).starts_with(&at), "{}", there.url("/".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_view_using_the_door_as_its_proxy_gets_the_machines_ports_and_nothing_else() {
    let fake = Fake::start().await;
    let phone = paired("web-proxy", &fake).await;
    // Two servers on the machine: the page the person opened, and one that the page asks for.
    let page = page().await;
    let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let other = api.local_addr().expect("bound").port();
    let (got, mut heads) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = api.accept().await {
            let (mut request, mut part) = (Vec::new(), [0; 2048]);
            loop {
                let read = socket.read(&mut part).await.unwrap_or(0);
                request.extend_from_slice(&part[..read]);
                // A form is read whole: its six bytes follow the head.
                if read == 0 || !request.starts_with(b"POST ") || request.ends_with(b"abcdef") {
                    break;
                }
            }
            let _ = got.send(String::from_utf8_lossy(&request).into_owned());
            let reply = b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\nfrom the api";
            let _ = socket.write_all(reply).await;
        }
    });
    let web = phone.core.open_web_app(fake.id.clone(), page).await.expect("opened");
    let proxy = web.proxy("/admin?tab=2".into());
    let basic = |name: &str, password: &str| {
        let password = format!("{name}:{password}");
        let password = data_encoding::BASE64.encode(password.as_bytes());
        format!("proxy-authorization: Basic {password}\r\n")
    };
    let password = basic(&proxy.name, &proxy.password);
    let ask = async |request: String| {
        let mut tcp =
            tokio::net::TcpStream::connect(("127.0.0.1", proxy.port)).await.expect("listens");
        tcp.write_all(request.as_bytes()).await.expect("sent");
        let mut reply = String::new();
        tokio::time::timeout(at_once(), tcp.read_to_string(&mut reply))
            .await
            .expect("closed")
            .expect("read");
        reply
    };
    let get = |address: &str, headers: &str| {
        format!("GET {address} HTTP/1.1\r\nhost: localhost:{other}\r\n{headers}\r\n")
    };

    // The first address's name never goes on to the machine, even with the password.
    for address in ["http://kalareach.localhost/", "http://KalaReach.Localhost:80/.kalareach/x/"] {
        let request = format!(
            "GET {address} HTTP/1.1\r\n{}\r\n",
            basic(&web.proxy("/".into()).name, &web.proxy("/".into()).password)
        );
        let reply = ask(request).await;
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    }
    // The web view's first address: asked for the password under a name that only this address
    // gives, and then sent on to the page.
    let first = format!("GET {} HTTP/1.1\r\nhost: kalareach.localhost\r\n", proxy.first);
    let reply = ask(format!("{first}\r\n")).await;
    assert!(reply.starts_with("HTTP/1.1 407 "), "{reply}");
    let asks = format!("proxy-authenticate: Basic realm=\"{}\"\r\n", proxy.realm);
    assert!(reply.contains(&asks), "{reply}");
    let reply = ask(format!("{first}{password}\r\n")).await;
    assert!(reply.starts_with("HTTP/1.1 303 "), "{reply}");
    assert!(
        reply.contains(&format!("location: http://localhost:{page}/admin?tab=2\r\n")),
        "{reply}"
    );
    assert!(!reply.contains("set-cookie"), "{reply}");

    // Another app on the phone gets nothing, whatever it names, and doesn't learn the name. The
    // secret of the other way in, the cookie's, is not the password.
    let url = web.url("/".into());
    let cookie = url.rsplit('/').nth(1).unwrap();
    for request in [
        get(&format!("http://localhost:{other}/"), ""),
        get(&format!("http://localhost:{other}/"), &basic(&proxy.name, "guess")),
        get(&format!("http://localhost:{other}/"), &basic(&proxy.name, cookie)),
        get("http://kalareach.localhost/.kalareach/guess/", ""),
        format!("CONNECT localhost:{other} HTTP/1.1\r\n\r\n"),
    ] {
        let reply = ask(request).await;
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
        assert!(!reply.contains(&proxy.realm), "{reply}");
    }
    // Nothing but the machine's localhost, even with the password.
    for address in ["http://example.com/", "http://192.168.1.1/", "http://localhost.example:80/"] {
        let reply = ask(get(address, &password)).await;
        assert!(reply.starts_with("HTTP/1.1 403"), "{address}: {reply}");
    }
    let reply = ask(format!("CONNECT example.com:443 HTTP/1.1\r\n{password}\r\n")).await;
    assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    assert!(heads.try_recv().is_err());

    // Another port of the machine, by any of this phone's names for itself. The server gets the
    // request as if it had come to it directly.
    let names = ["localhost", "127.0.0.1", "[::1]", "0.0.0.0", "shop.localhost", "LocalHost."];
    for name in names.into_iter().chain(["[::ffff:127.0.0.1]", "[::ffff:0.0.0.0]"]) {
        let headers = format!(
            "{password}proxy-connection: keep-alive\r\nconnection: keep-alive\r\ncookie: a=1\r\n"
        );
        let reply = ask(get(&format!("http://{name}:{other}/api?q=1"), &headers)).await;
        assert!(reply.ends_with("from the api"), "{name}: {reply}");
        let head = heads.recv().await.expect("arrived");
        assert_eq!(
            head,
            format!(
                "GET /api?q=1 HTTP/1.1\r\nhost: localhost:{other}\r\ncookie: a=1\r\n\
                 connection: close\r\n\r\n"
            ),
        );
    }
    // A server that keeps the connection anyway: the next request on it doesn't reach it, so it
    // can't go to the wrong port, nor the password with it.
    let keeps = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let kept = keeps.local_addr().expect("bound").port();
    let (more, mut followed) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut socket, _) = keeps.accept().await.expect("asked");
        let mut request = [0; 2048];
        let _ = socket.read(&mut request).await;
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok").await;
        let read = socket.read(&mut request).await.unwrap_or(0);
        let _ = more.send(read);
    });
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", proxy.port)).await.expect("listens");
    let first = get(&format!("http://localhost:{kept}/"), &password);
    tcp.write_all(first.as_bytes()).await.expect("sent");
    let mut reply = [0; 40];
    tokio::time::timeout(at_once(), tcp.read_exact(&mut reply))
        .await
        .expect("in time")
        .expect("ok");
    assert!(reply.ends_with(b"\r\n\r\nok"), "{}", String::from_utf8_lossy(&reply));
    tcp.write_all(get(&format!("http://localhost:{other}/"), &password).as_bytes())
        .await
        .expect("sent");
    let mut rest = Vec::new();
    let closed = tokio::time::timeout(at_once(), tcp.read_to_end(&mut rest)).await;
    assert!(closed.is_ok() && rest.is_empty(), "{}", String::from_utf8_lossy(&rest));
    assert_eq!(followed.recv().await, Some(0), "the next request reached the first server");

    // A form arrives once and whole, however it is cut up on its way.
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", proxy.port)).await.expect("listens");
    let form = format!(
        "POST http://localhost:{other}/form HTTP/1.1\r\n{password}content-length: 6\r\n\r\nab"
    );
    tcp.write_all(form.as_bytes()).await.expect("sent");
    tokio::time::sleep(Duration::from_millis(200)).await;
    tcp.write_all(b"cdef").await.expect("sent");
    let mut reply = String::new();
    tokio::time::timeout(at_once(), tcp.read_to_string(&mut reply))
        .await
        .expect("in time")
        .expect("read");
    assert!(reply.ends_with("from the api"), "{reply}");
    let got = heads.recv().await.expect("arrived");
    assert!(
        got.starts_with("POST /form HTTP/1.1\r\n") && got.ends_with("\r\n\r\nabcdef"),
        "{got:?}"
    );
    // A body that doesn't say how long it is can't be told from a next request.
    let chunked = format!(
        "POST http://localhost:{other}/ HTTP/1.1\r\n{password}transfer-encoding: chunked\r\n\r\n"
    );
    let reply = ask(chunked).await;
    assert!(reply.starts_with("HTTP/1.1 411 "), "{reply}");

    // A tunnel, as a WebSocket takes one.
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", proxy.port)).await.expect("listens");
    let connect = format!("CONNECT localhost:{other} HTTP/1.1\r\n{password}\r\n");
    tcp.write_all(connect.as_bytes()).await.expect("sent");
    let mut reply = [0; 39];
    tcp.read_exact(&mut reply).await.expect("opened");
    assert_eq!(&reply, b"HTTP/1.1 200 Connection established\r\n\r\n");
    tcp.write_all(b"GET /socket HTTP/1.1\r\n\r\n").await.expect("sent");
    let mut reply = String::new();
    tcp.read_to_string(&mut reply).await.expect("read");
    assert!(reply.ends_with("from the api"), "{reply}");
    assert_eq!(heads.recv().await.expect("arrived"), "GET /socket HTTP/1.1\r\n\r\n");
    // The page's own port goes the same way, and one that nothing listens on says so.
    let reply = ask(get(&format!("http://localhost:{page}/"), &password)).await;
    assert!(reply.ends_with("hello from the machine"), "{reply}");
    let reply = ask(get("http://localhost:1/", &password)).await;
    assert!(reply.starts_with("HTTP/1.1 502"), "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_from_a_notification_gets_through_while_the_app_starts_up() {
    let fake = Fake::start().await;
    let phone = paired("answer-launch", &fake).await;
    fake.ask("a3");
    wait("the ask", || phone.screen.cards.lock().unwrap()[0].asks.len() == 1).await;
    // A button starts the app behind the screen, and the computer takes a moment to reply.
    let _last = LAST.write().await;
    let phone = restarted(phone);
    fake.slow.store(2000, Ordering::SeqCst);
    let note = Note {
        machine: fake.id.clone(),
        session: SESSION.into(),
        at: 1,
        title: "Claude Code".into(),
        folder: String::new(),
        body: "Run: npm install".into(),
        what: NoteWhat::Permission { ask: "a3".into() },
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
        asks: false,
    };
    let keys = phone.keep.clone();
    let started = Instant::now();
    let answering = tokio::task::spawn_blocking(move || {
        let one = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("one");
        one.block_on(answer_from_push(note, Answer::Allow { always: None }, 15, keys))
    });
    // Meanwhile the app comes to the front and connects, over its own endpoint.
    tokio::time::sleep(Duration::from_millis(500)).await;
    phone.core.active(true);
    answering.await.expect("ran").expect("answered");
    assert!(started.elapsed() < Duration::from_secs(6), "took {:?}", started.elapsed());
    assert_eq!(fake.done(|d| d.answered.len()), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_does_not_wait_for_another_that_cannot_get_through() {
    let fake = Fake::start().await;
    let phone = paired("answer-two", &fake).await;
    fake.ask("a4");
    wait("the ask", || phone.screen.cards.lock().unwrap()[0].asks.len() == 1).await;
    let _last = LAST.write().await;
    let phone = restarted(phone);
    let note = |machine: &str| Note {
        machine: machine.to_owned(),
        session: SESSION.into(),
        at: 1,
        title: "Claude Code".into(),
        folder: String::new(),
        body: "Run: npm install".into(),
        what: NoteWhat::Permission { ask: "a4".into() },
        sent: 0,
        open: None,
        cut_ok: false,
        whole: None,
        asks: false,
    };
    // A button for a computer that is off, and then one for this computer.
    let off = SecretKey::generate().public().to_string();
    let (keys, other) = (phone.keep.clone(), note(&off));
    let waiting = tokio::spawn(answer_from_push(other, Answer::Deny { say: None }, 8, keys));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    let allow = Answer::Allow { always: None };
    answer_from_push(note(&fake.id), allow, 15, phone.keep.clone()).await.expect("answered");
    assert!(started.elapsed() < Duration::from_secs(4), "took {:?}", started.elapsed());
    assert!(waiting.await.expect("ran").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_whose_reply_got_lost_is_saved_once() {
    let fake = Fake::start().await;
    let phone = paired("upload-once", &fake).await;
    let (path, bytes) = phone.file(200 * 1024);
    fake.drop_upload_reply.store(true, Ordering::SeqCst);
    let file = phone.upload(&fake, path).await.expect("uploaded");
    assert_eq!(file.file.size, bytes.len() as u64);
    assert_eq!(fake.done(|d| d.uploads.len()), 1);
}

/// A row that grows before the start of what is here, while the page with it is on its way.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_that_grew_before_its_page_came_goes_on_growing() {
    let fake = Fake::start().await;
    let line = |text: &str| What::Wrote { text: text.into(), writing: true };
    (1..=9).for_each(|_| fake.put(line("One")));
    fake.first.store(3, Ordering::SeqCst);
    let phone = paired("grew", &fake).await;
    let talk = phone.core.watch_conversation(fake.id.clone(), SESSION.into(), phone.screen.clone());
    let places = || phone.screen.items.lock().unwrap().iter().map(|i| i.place).collect::<Vec<_>>();
    wait("the newest", || places() == [7, 8, 9]).await;
    let more = |rev: u64, after: u64, text: &str| kr_wire::Event::More {
        session: SESSION.into(),
        epoch: "e1".into(),
        item: fake.item(2).id,
        rev,
        after,
        text: text.into(),
    };
    // It was sent whole once, and then only what came behind it.
    let whole = kr_wire::Event::Items {
        session: SESSION.into(),
        epoch: "e1".into(),
        fresh: false,
        older: false,
        items: vec![Item { rev: 10, ..fake.item(2) }],
    };
    fake.say_event(whole);
    tokio::time::sleep(Duration::from_millis(100)).await;
    *fake.before_page.lock().unwrap() = Some(more(11, 3, ", two"));
    talk.older().await;
    wait("all of them", || places().len() == 9).await;
    fake.say_event(more(12, 8, ", three"));
    let grown = line("One, two, three");
    wait("the third piece", || phone.screen.items.lock().unwrap()[1].what == grown).await;
}
