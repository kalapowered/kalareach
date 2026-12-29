// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A real `kr main` and a phone made of `kr-net`, over a relay and a pairing server on this
//! computer: what a phone can do, and who can't get in.

#![cfg(unix)]

use kr_net::iroh::endpoint::{Connection, RecvStream, SendStream};
use kr_net::iroh::{Endpoint, EndpointId, SecretKey};
use kr_net::{About, Code, Frames, closed_with, send, send_term};
use kr_wire::term::Term;
use kr_wire::{Call, Event, Got, Hello, Open, Opened, Request, TermSize, Why, closed};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

const SOON: Duration = Duration::from_secs(20);

/// A home folder of its own with a `kr main` in it.
struct Machine {
    home: PathBuf,
    main: Child,
    sessions: Vec<String>,
}

impl Machine {
    fn start() -> Machine {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        // Short, because a socket's path has about 100 characters at most.
        let home = PathBuf::from(format!("/tmp/kr-phones-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let main = Self::spawn(&home);
        let machine = Machine { home, main, sessions: Vec::new() };
        machine.socket();
        machine
    }

    fn spawn(home: &PathBuf) -> Child {
        let local = kr_net::testing::local();
        Command::new(env!("CARGO_BIN_EXE_kr"))
            .arg("main")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", home)
            .env("KR_HOME", home.join(".kalareach"))
            .env("KR_TEST_RELAY", &local.relay)
            .env("KR_TEST_API", &local.api)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap()
    }

    fn restart(&mut self) {
        self.stop();
        self.main = Self::spawn(&self.home);
        self.socket();
    }

    fn stop(&mut self) {
        // SAFETY: the id is of a child that hasn't been waited for.
        unsafe { libc::kill(self.main.id() as i32, libc::SIGTERM) };
        self.main.wait().unwrap();
    }

    /// The main process's socket, once it greets.
    fn socket(&self) -> UnixStream {
        let path = self.home.join(".kalareach/run/main");
        let start = Instant::now();
        loop {
            if let Ok(mut stream) = UnixStream::connect(&path) {
                stream.set_read_timeout(Some(SOON)).unwrap();
                if let Some(hello) = read(&mut stream) {
                    assert_eq!(hello["from"], "hello");
                    return stream;
                }
            }
            assert!(start.elapsed() < SOON, "kr main didn't come up");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Shows a code, as `kr pair` does, and returns the socket that hears what happens.
    fn show_code(&self) -> (UnixStream, Code) {
        let mut socket = self.socket();
        write(&mut socket, &json!({"to": "pair"}));
        loop {
            let news = read(&mut socket).expect("news about the code")["news"].clone();
            if news["news"] == "code" {
                return (socket, Code::read(news["code"].as_str().unwrap()).unwrap());
            }
        }
    }

    fn remove(&self, pairing: &str) {
        let mut socket = self.socket();
        write(&mut socket, &json!({"to": "remove", "phone": pairing}));
        let removed = read(&mut socket).unwrap();
        assert_eq!(removed["phone"]["id"], pairing, "{removed}");
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let sessions = std::mem::take(&mut self.sessions);
        if !sessions.is_empty() && self.main.try_wait().ok().flatten().is_none() {
            for session in sessions {
                let mut socket = self.socket();
                let call = json!({"do": "close", "session": session});
                write(&mut socket, &json!({"to": "call", "call": call}));
                read(&mut socket);
            }
        }
        let _ = self.main.kill();
        let _ = self.main.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn write(socket: &mut UnixStream, value: &Value) {
    socket.write_all(&kr_wire::frame(value)).unwrap();
}

fn read(socket: &mut UnixStream) -> Option<Value> {
    let mut len = [0; 4];
    socket.read_exact(&mut len).ok()?;
    let mut json = vec![0; u32::from_be_bytes(len) as usize];
    socket.read_exact(&mut json).ok()?;
    serde_json::from_slice(&json).ok()
}

struct Phone {
    endpoint: Endpoint,
    machine: EndpointId,
    pairing: String,
}

impl Phone {
    async fn endpoint() -> Endpoint {
        kr_net::testing::local();
        kr_net::endpoint(SecretKey::generate(), &[]).await.unwrap()
    }

    async fn pair(endpoint: Endpoint, machine: &Machine) -> Phone {
        let (mut socket, code) = machine.show_code();
        let about = About { name: "Riley's iPhone".into(), system: "iOS 27.2".into() };
        let paired = timeout(SOON, kr_net::pair(&endpoint, &code, &about, |_| {}, |_| true))
            .await
            .unwrap()
            .unwrap();
        loop {
            let news = read(&mut socket).expect("news that it paired")["news"].clone();
            if news["news"] == "paired" {
                assert_eq!(news["name"], "Riley's iPhone");
                break;
            }
        }
        Phone { endpoint, machine: paired.machine, pairing: paired.pairing }
    }

    async fn connect(&self) -> Connection {
        let address = kr_net::address(self.machine);
        timeout(SOON, self.endpoint.connect(address, kr_wire::ALPN)).await.unwrap().unwrap()
    }

    /// A connection with a control stream, and its welcome.
    async fn control(&self) -> Control {
        let connection = self.connect().await;
        let (mut to, from) = connection.open_bi().await.unwrap();
        let hello = Hello {
            wire: kr_wire::WIRE,
            app: "test".into(),
            name: "Riley's iPhone".into(),
            system: "iOS 27.2".into(),
        };
        send(&mut to, &Open::Control { hello }).await.unwrap();
        let mut from = Frames::new(from);
        let welcome: Event = timeout(SOON, from.next()).await.unwrap().unwrap().unwrap();
        let Event::Welcome { pairing, machine, .. } = welcome else {
            panic!("no welcome: {welcome:?}")
        };
        assert_eq!(pairing, self.pairing);
        assert_eq!(machine.id, self.machine.to_string());
        Control { connection, to, from, id: 0, name: machine.name }
    }

    /// The stream of a request that isn't the control stream, and the machine's answer.
    async fn open(connection: &Connection, open: Open) -> (SendStream, Frames, Opened) {
        let (mut to, from) = connection.open_bi().await.unwrap();
        send(&mut to, &open).await.unwrap();
        let mut from = Frames::new(from);
        let opened = timeout(SOON, from.next()).await.unwrap().unwrap().unwrap();
        (to, from, opened)
    }
}

struct Control {
    connection: Connection,
    to: SendStream,
    from: Frames,
    id: u64,
    name: String,
}

impl Control {
    async fn call(&mut self, key: Option<&str>, call: Call) -> Got {
        self.id += 1;
        let request = Request { id: self.id, key: key.map(str::to_owned), call };
        send(&mut self.to, &request).await.unwrap();
        loop {
            let event = timeout(SOON, self.from.next()).await.unwrap().unwrap().unwrap();
            if let Event::Reply { id, got } = event
                && id == self.id
            {
                return got;
            }
        }
    }

    async fn start_session(&mut self, machine: &mut Machine) -> String {
        let folder = Some(machine.home.to_string_lossy().into_owned());
        let call = Call::Start { app: None, folder, window: false };
        let Got::Started { session } = self.call(Some("start"), call).await else {
            panic!("no session started")
        };
        machine.sessions.push(session.clone());
        session
    }
}

/// Why the machine closed the connection.
async fn closed_why(connection: &Connection) -> Option<u32> {
    closed_with(&timeout(SOON, connection.closed()).await.unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn only_paired_phones_get_in_until_removed() {
    let machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    assert!(matches!(control.call(None, Call::Ping).await, Got::Done));

    let stranger =
        Phone { endpoint: Phone::endpoint().await, machine: phone.machine, pairing: String::new() };
    assert_eq!(closed_why(&stranger.connect().await).await, Some(closed::NOT_PAIRED));

    // Removing closes at once, and the phone is as much a stranger as any.
    machine.remove(&phone.pairing);
    assert_eq!(closed_why(&control.connection).await, Some(closed::NOT_PAIRED));
    assert_eq!(closed_why(&phone.connect().await).await, Some(closed::NOT_PAIRED));

    // Pairing again works the first time, and a removal of the old pairing does nothing to it.
    let old = phone.pairing;
    let phone = Phone::pair(phone.endpoint, &machine).await;
    assert_ne!(phone.pairing, old);
    let mut control = phone.control().await;
    let leave = Call::Leave { pairing: old };
    assert!(matches!(control.call(Some("late"), leave).await, Got::Done));
    let mut control = phone.control().await;
    let Got::Phones { phones } = control.call(None, Call::Phones).await else { panic!() };
    assert_eq!(phones.len(), 1);
    assert!(phones[0].this && phones[0].here);

    // A phone that removes itself hears that it is done, and then the connection goes.
    let leave = Call::Leave { pairing: phone.pairing.clone() };
    assert!(matches!(control.call(None, leave).await, Got::Done));
    assert_eq!(closed_why(&control.connection).await, Some(closed::NOT_PAIRED));
    assert_eq!(closed_why(&phone.connect().await).await, Some(closed::NOT_PAIRED));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_with_a_key_is_done_once_also_after_a_restart() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let rename = |name: &str| Call::Rename { name: name.to_owned() };
    assert!(matches!(control.call(Some("k1"), rename("One")).await, Got::Done));
    assert!(matches!(control.call(None, rename("Two")).await, Got::Done));
    assert!(matches!(control.call(Some("k1"), rename("One")).await, Got::Done));
    assert_eq!(phone.control().await.name, "Two");

    machine.restart();
    assert_eq!(closed_why(&control.connection).await, Some(closed::RESTARTING));
    let mut control = phone.control().await;
    assert!(matches!(control.call(Some("k1"), rename("One")).await, Got::Done));
    assert_eq!(phone.control().await.name, "Two");
}

/// What a terminal stream says, until the output holds `wanted`.
async fn until(from: &mut Frames, wanted: &str, seen: &mut Vec<u8>) -> u64 {
    loop {
        let frame = timeout(SOON, from.term()).await.unwrap().unwrap().unwrap();
        let (offset, bytes) = match frame {
            Term::Output { offset, bytes } | Term::Snapshot { offset, bytes } => (offset, bytes),
            _ => continue,
        };
        seen.extend(&bytes);
        if String::from_utf8_lossy(seen).contains(wanted) {
            return offset + bytes.len() as u64;
        }
    }
}

fn terminal(session: &str, from: Option<u64>) -> Open {
    let size = TermSize { cols: 80, rows: 24 };
    Open::Terminal { session: session.to_owned(), from, size, screen: "screen".into() }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_terminal_types_once_and_comes_back_where_it_was() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;

    let (mut to, mut from, opened) =
        Phone::open(&control.connection, terminal(&session, None)).await;
    assert!(matches!(opened, Opened::Terminal { .. }), "{opened:?}");
    let input = |number, bytes: &str| Term::Input { number, bytes: bytes.into() };
    send_term(&mut to, &input(1, "echo Mark-a$((1+1))\n")).await.unwrap();
    let mut seen = Vec::new();
    let at = until(&mut from, "Mark-a2", &mut seen).await;
    send_term(&mut to, &Term::Seen { offset: at }).await.unwrap();

    // The connection goes and comes back, and the last input is sent again.
    send_term(&mut to, &input(2, "echo Mark-b$((1+1))\n")).await.unwrap();
    let mut seen = Vec::new();
    let at = until(&mut from, "Mark-b2", &mut seen).await;
    control.connection.close(0u32.into(), b"");
    let control = phone.control().await;
    let (mut to, mut from, _) =
        Phone::open(&control.connection, terminal(&session, Some(at))).await;
    send_term(&mut to, &input(2, "echo Mark-b$((1+1))\n")).await.unwrap();
    send_term(&mut to, &input(3, "echo Mark-c$((1+1))\n")).await.unwrap();
    let mut after = Vec::new();
    until(&mut from, "Mark-c2", &mut after).await;
    let after = String::from_utf8_lossy(&after);
    assert!(!after.contains("Mark-a2") && !after.contains("Mark-b2"), "{after}");

    // The end of the shell is told.
    send_term(&mut to, &input(4, "exit\n")).await.unwrap();
    loop {
        match timeout(SOON, from.term()).await.unwrap().unwrap() {
            Some(Term::Ended) => break,
            Some(_) => {}
            None => panic!("the stream ended without saying why"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn files_go_both_ways_and_localhost_is_forwarded() {
    let mut machine = Machine::start();
    let phone = Phone::pair(Phone::endpoint().await, &machine).await;
    let mut control = phone.control().await;
    let session = control.start_session(&mut machine).await;
    let connection = control.connection.clone();

    let upload = |name: &str| {
        let (connection, session, name) = (connection.clone(), session.clone(), name.to_owned());
        async move {
            let (mut to, from) = connection.open_bi().await.unwrap();
            let open = Open::Upload { session, name, size: 5 };
            send(&mut to, &open).await.unwrap();
            to.write_all(b"hello").await.unwrap();
            let opened: Opened =
                timeout(SOON, Frames::new(from).next()).await.unwrap().unwrap().unwrap();
            let Opened::Uploaded { file } = opened else { panic!("{opened:?}") };
            file
        }
    };
    let first = upload("../../notes.txt").await;
    let second = upload("notes.txt").await;
    assert!(first.path.starts_with("/tmp/kalareach-"), "{}", first.path);
    assert!(first.path.ends_with(&format!("/{session}/notes.txt")), "{}", first.path);
    assert!(second.path.ends_with(&format!("/{session}/notes-2.txt")), "{}", second.path);

    let open = Open::Download { path: second.path.clone() };
    let (_to, from, opened) = Phone::open(&connection, open).await;
    let Opened::Sending { file } = opened else { panic!("{opened:?}") };
    assert_eq!((file.size, file.mime.as_str()), (5, "text/plain"));
    let mut bytes = Vec::new();
    read_all(from.into_stream(), &mut bytes).await;
    assert_eq!(bytes, b"hello");

    let open = Open::Download { path: machine.home.join("none").to_string_lossy().into_owned() };
    let (.., opened) = Phone::open(&connection, open).await;
    assert!(matches!(opened, Opened::No { failure } if failure.why == Why::Gone));

    // Uploads stay after the test otherwise.
    for file in [&first, &second] {
        std::fs::remove_file(&file.path).unwrap();
    }
    std::fs::remove_dir(std::path::Path::new(&first.path).parent().unwrap()).unwrap();

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut buf = [0; 4];
                while socket.read_exact(&mut buf).await.is_ok() {
                    socket.write_all(&buf).await.unwrap();
                }
            });
        }
    });
    let (mut to, from, opened) = Phone::open(&connection, Open::Forward { port }).await;
    assert!(matches!(opened, Opened::Forwarding), "{opened:?}");
    to.write_all(b"ping").await.unwrap();
    let mut from = from.into_stream();
    let mut answer = [0; 4];
    timeout(SOON, from.read_exact(&mut answer)).await.unwrap().unwrap();
    assert_eq!(&answer, b"ping");

    // Nothing listens on a port that was just freed.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (.., opened) = Phone::open(&connection, Open::Forward { port: free }).await;
    assert!(matches!(opened, Opened::No { failure } if failure.why == Why::NothingThere));
}

async fn read_all(mut from: RecvStream, into: &mut Vec<u8>) {
    let mut buf = [0; 4096];
    while let Some(n) = timeout(SOON, from.read(&mut buf)).await.unwrap().unwrap() {
        into.extend(&buf[..n]);
    }
}
