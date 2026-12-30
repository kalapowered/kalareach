// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The core of the phone apps against a real `kr main`, over a relay and a pairing server on this
//! computer.

#![cfg(unix)]

mod machine;

use kr_core::*;
use kr_wire::{Answer, TermSize, When, Why};
use machine::{Machine, SOON};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
struct Screen {
    cards: Mutex<Vec<MachineCard>>,
    drawn: Mutex<Vec<u8>>,
    sending: Mutex<Vec<Sending>>,
}

impl MachinesListener for Screen {
    fn machines(&self, machines: Vec<MachineCard>) {
        *self.cards.lock().unwrap() = machines;
    }
    fn ask_over(&self, _machine: String, _ask: String, _over: kr_wire::AskOver) {}
}

impl ConversationListener for Screen {
    fn items(&self, _items: Vec<kr_wire::Item>, _fresh: bool, _older: bool) {}
    fn sending(&self, sending: Vec<Sending>) {
        *self.sending.lock().unwrap() = sending;
    }
    fn session(&self, _session: kr_wire::Session) {}
    fn screen(&self, _screen: Option<kr_wire::ScreenText>) {}
    fn link(&self, _link: MachineLink) {}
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
        panic!("the terminal had a problem: {text}");
    }
    fn ended(&self) {}
}

impl TransferProgress for Screen {
    fn progress(&self, _done: u64, _total: u64) -> bool {
        true
    }
}

impl PairListener for Screen {
    fn step(&self, _step: PairStep) {}
}

impl Screen {
    fn card(&self) -> MachineCard {
        self.cards.lock().unwrap().first().expect("a machine").clone()
    }

    fn drawn(&self, wanted: &str) -> bool {
        String::from_utf8_lossy(&self.drawn.lock().unwrap()).contains(wanted)
    }

    fn connected(&self) -> bool {
        self.cards.lock().unwrap().first().is_some_and(|c| c.link == MachineLink::Connected)
    }
}

/// A terminal view that is left, and keeps what it is told.
#[derive(Default)]
struct Left {
    drawn: Mutex<Vec<u8>>,
    told: Mutex<String>,
}

impl TerminalScreen for Left {
    fn clear(&self) {}
    fn draw(&self, bytes: Vec<u8>) {
        self.drawn.lock().unwrap().extend(bytes);
    }
    fn size(&self, _size: TermSize) {}
    fn link(&self, _link: MachineLink) {}
    fn problem(&self, text: String) {
        self.told.lock().unwrap().push_str(&text);
    }
    fn ended(&self) {}
}

async fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let started = Instant::now();
    while !until() {
        assert!(started.elapsed() < SOON, "waited too long for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A terminal view that keeps nothing over a change of width: the worst that a real one may do.
#[derive(Default)]
struct Cuts {
    size: Mutex<(u16, u16)>,
    clears: Mutex<usize>,
    drawn: Mutex<Vec<u8>>,
}

impl TerminalScreen for Cuts {
    fn clear(&self) {
        *self.clears.lock().unwrap() += 1;
        self.drawn.lock().unwrap().clear();
    }
    fn draw(&self, bytes: Vec<u8>) {
        self.drawn.lock().unwrap().extend(bytes);
    }
    fn size(&self, size: TermSize) {
        let mut had = self.size.lock().unwrap();
        if had.0 != size.cols {
            self.drawn.lock().unwrap().clear();
        }
        *had = (size.cols, size.rows);
    }
    fn link(&self, _link: MachineLink) {}
    fn problem(&self, text: String) {
        panic!("the terminal had a problem: {text}");
    }
    fn ended(&self) {}
}

impl Cuts {
    fn shows(&self, cols: u16, wanted: &str) -> bool {
        self.size.lock().unwrap().0 == cols && self.count(wanted) > 0
    }

    fn count(&self, wanted: &str) -> usize {
        String::from_utf8_lossy(&self.drawn.lock().unwrap()).matches(wanted).count()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_size_keeps_every_character() {
    let mut machine = Machine::start();
    let folder = machine.home.join("phone").to_string_lossy().into_owned();
    let setup = CoreSetup {
        folder,
        phone: "Riley's iPhone".into(),
        system: "iOS 27.2".into(),
        version: "0.1.0 (1)".into(),
    };
    let core = Core::new(setup, Arc::new(Keychain::default())).expect("a core");
    let screen = Arc::new(Screen::default());
    let _watch = core.watch_machines(screen.clone());
    core.active(true);
    let (_socket, code) = machine.show_code();
    let id = core.pair(code.link(), screen.clone()).await.expect("paired");
    wait("the machine", || screen.connected()).await;
    let home = machine.home.to_string_lossy().into_owned();
    let session = core.start(id.clone(), None, Some(home), false).await.expect("started");
    machine.sessions.push(session.clone());

    let view = Arc::new(Cuts::default());
    let wide = TermSize { cols: 100, rows: 24 };
    let terminal = core.terminal(id.clone(), session.clone(), wide, view.clone());
    // A line wider than the narrow screen, and then enough lines to take it off the screen.
    let long = "Long-2-abcdefghijklmnopqrstuvwxyz-ABCDEFGHIJKLMNOPQRSTUVWXYZ-0123456789-end";
    terminal.type_in(format!("echo {}\n", long.replace('2', "$((1+1))")).into_bytes());
    wait("the long line", || view.shows(100, long)).await;
    terminal.type_in(b"seq 40; echo Done-$((1+1))\n".to_vec());
    wait("the lines after it", || view.shows(100, "Done-2")).await;

    // The session takes a phone's size when the phone types.
    for cols in [40, 100] {
        terminal.fits(TermSize { cols, rows: 24 });
        terminal.type_in(b"\n".to_vec());
        wait("every character at the new size", || view.shows(cols, long)).await;
    }

    // More rows are taken as they come, with no new screen.
    let clears = *view.clears.lock().unwrap();
    terminal.fits(TermSize { cols: 100, rows: 30 });
    terminal.type_in(b"echo After-$((1+1))\n".to_vec());
    wait("the new rows", || view.size.lock().unwrap().1 == 30 && view.shows(100, "After-2")).await;
    assert_eq!(*view.clears.lock().unwrap(), clears);
    assert_eq!(view.count("After-2"), 1, "typed once");

    // Fewer rows may cost a view some of them, so they come with a new screen.
    terminal.fits(TermSize { cols: 100, rows: 20 });
    terminal.type_in(b"\n".to_vec());
    wait("a new screen", || view.size.lock().unwrap().1 == 20 && view.shows(100, long)).await;
    assert!(*view.clears.lock().unwrap() > clears);

    core.close(id, session.clone()).await.expect("closed");
    machine.sessions.retain(|s| s != &session);
}

/// Its only phone is removed while the app is away. kr stays for it, over a restart too, so the
/// app can say why it can't get in.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_was_away_when_it_was_removed_says_so() {
    let mut machine = Machine::start();
    let setup = CoreSetup {
        folder: machine.home.join("phone").to_string_lossy().into_owned(),
        phone: "Riley's iPhone".into(),
        system: "iOS 27.2".into(),
        version: "0.1.0 (1)".into(),
    };
    let core = Core::new(setup, Arc::new(Keychain::default())).expect("a core");
    let screen = Arc::new(Screen::default());
    let _watch = core.watch_machines(screen.clone());
    core.active(true);
    let (_socket, code) = machine.show_code();
    let id = core.pair(code.link(), screen.clone()).await.expect("paired");
    wait("the machine", || screen.connected()).await;
    let phone = core.phones(id).await.expect("phones").remove(0);

    core.active(false);
    wait("the app to let go", || !screen.connected()).await;
    // Its goodbye has to be there first, or kr takes it for the answer to the removal.
    tokio::time::sleep(Duration::from_secs(2)).await;
    machine.remove(&phone.id);
    machine.restart();
    // Longer than kr stays for nobody.
    tokio::time::sleep(Duration::from_secs(14)).await;
    core.active(true);
    wait("the removal", || screen.card().link == MachineLink::Removed).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_apps_core_does_everything_against_a_real_kr() {
    let mut machine = Machine::start();
    let folder = machine.home.join("phone").to_string_lossy().into_owned();
    let setup = CoreSetup {
        folder: folder.clone(),
        phone: "Riley's iPhone".into(),
        system: "iOS 27.2".into(),
        version: "0.1.0 (1)".into(),
    };
    let core = Core::new(setup, Arc::new(Keychain::default())).expect("a core");
    let screen = Arc::new(Screen::default());
    let _watch = core.watch_machines(screen.clone());
    core.active(true);

    let (_socket, code) = machine.show_code();
    let id = core.pair(code.link(), screen.clone()).await.expect("paired");
    wait("the machine", || screen.connected()).await;
    let name = screen.card().machine.name;
    assert!(!name.is_empty());

    // Settings and the list of phones.
    core.rename_machine(id.clone(), "Attic".into()).await.expect("renamed");
    wait("the new name", || screen.card().machine.name == "Attic").await;
    let phones = core.phones(id.clone()).await.expect("phones");
    assert_eq!(phones.len(), 1);
    assert_eq!(phones[0].name, "Riley's iPhone");
    assert!(phones[0].this);
    let home = machine.home.to_string_lossy().into_owned();
    core.folders(id.clone(), String::new()).await.expect("folders");

    // A session, and its terminal.
    let session = core.start(id.clone(), None, Some(home), false).await.expect("started");
    machine.sessions.push(session.clone());
    wait("the session", || screen.card().sessions.iter().any(|s| s.id == session)).await;
    let size = TermSize { cols: 80, rows: 24 };
    let terminal = core.terminal(id.clone(), session.clone(), size, screen.clone());
    terminal.type_in(b"echo Mark-a$((1+1))\n".to_vec());
    wait("the output", || screen.drawn("Mark-a2")).await;

    // Something meant for a program that isn't in front any more is refused, and the person hears it.
    let _talk = core.watch_conversation(id.clone(), session.clone(), screen.clone());
    let front = screen.card().sessions[0].front;
    core.say(id.clone(), session.clone(), front + 1, "hello".into(), Vec::new(), When::Queue);
    wait("the refusal", || {
        screen.sending.lock().unwrap().first().is_some_and(|s| s.failed.is_some())
    })
    .await;

    // Nobody asked anything.
    let allow = Answer::Allow { always: None };
    let unknown = core.answer(id.clone(), "none".into(), allow).await;
    assert!(matches!(unknown, Err(Trouble::Refused { why: Why::Gone, .. })), "{unknown:?}");

    // kr restarts, for an update say. The session lives on and the phone comes back to it.
    machine.restart();
    terminal.type_in(b"echo Mark-b$((1+1))\n".to_vec());
    wait("the output after the restart", || screen.drawn("Mark-b2")).await;
    wait("the machine again", || screen.connected()).await;

    // What was typed while the computer was away goes with a screen that is left, and it says so.
    let left = Arc::new(Left::default());
    let other = core.terminal(id.clone(), session.clone(), size, left.clone());
    wait("the second screen", || !left.drawn.lock().unwrap().is_empty()).await;
    machine.turn_off();
    wait("the computer away", || !screen.connected()).await;
    other.type_in(b"echo never\n".to_vec());
    other.stop();
    wait("the word of it", || left.told.lock().unwrap().contains("may not have arrived")).await;
    machine.turn_on();
    wait("the computer back", || screen.connected()).await;

    // Files, both ways.
    let bytes: Vec<u8> = (0..2_000_000).map(|i| (i % 251) as u8).collect();
    let photo = format!("{folder}/photo.bin");
    std::fs::write(&photo, &bytes).expect("written");
    let file = core
        .upload(id.clone(), session.clone(), photo, "photo.bin".into(), screen.clone())
        .await
        .expect("uploaded");
    assert!(std::fs::read(&file.file.path).expect("on the machine") == bytes);
    let here = core
        .download(id.clone(), file.file.path.clone(), screen.clone())
        .await
        .expect("downloaded");
    assert!(std::fs::read(here).expect("on the phone") == bytes);
    std::fs::remove_file(&file.file.path).expect("removed");
    let uploads = std::path::Path::new(&file.file.path).parent().expect("a folder");
    let _ = std::fs::remove_dir(uploads);

    // A web server on the machine.
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = server.local_addr().expect("bound").port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut buf = [0; 1024];
                while let Ok(read @ 1..) = socket.read(&mut buf).await {
                    if socket.write_all(&buf[..read]).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let web = core.open_web_app(id.clone(), port).await.expect("opened");
    let url = web.url("/".into());
    let (host, knock) = url.strip_prefix("http://localhost:").unwrap().split_once('/').unwrap();
    let local: u16 = host.parse().unwrap();
    let connect =
        async || tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("listens");
    // Let in as the web view is: the address gives it a cookie.
    let mut tcp = connect().await;
    let knock = format!("GET /{knock} HTTP/1.1\r\nhost: localhost:{local}\r\n\r\n");
    tcp.write_all(knock.as_bytes()).await.expect("sent");
    let mut reply = String::new();
    tcp.read_to_string(&mut reply).await.expect("read");
    let given = reply.lines().find_map(|line| line.strip_prefix("set-cookie: ")).expect("a cookie");
    let cookie = given.split(';').next().expect("its value");
    let mut tcp = connect().await;
    let request = format!("GET / HTTP/1.1\r\nhost: localhost:{local}\r\ncookie: {cookie}\r\n\r\n");
    tcp.write_all(request.as_bytes()).await.expect("sent");
    let mut echoed = vec![0; request.len()];
    tcp.read_exact(&mut echoed).await.expect("came back");
    assert_eq!(echoed, request.as_bytes());
    tcp.write_all(b"ping").await.expect("sent");
    let mut answer = [0; 4];
    tcp.read_exact(&mut answer).await.expect("came back");
    assert_eq!(&answer, b"ping");

    // The session ends.
    core.close(id.clone(), session.clone()).await.expect("closed");
    wait("the session to go", || screen.card().sessions.iter().all(|s| s.id != session)).await;
    machine.sessions.retain(|s| s != &session);

    // Removing the phone at the computer says so on the phone, and it can forget the computer.
    machine.remove(&phones[0].id);
    wait("the removal", || screen.card().link == MachineLink::Removed).await;
    core.remove_machine(id).await.expect("removed");
    assert!(core.machines().is_empty());
}
