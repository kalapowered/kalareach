// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The network goes in the middle of everything that the core of the phone apps does with a real
//! `kr main`. Nothing may be lost or done twice. Every packet takes a while, as on a phone, so that
//! the cuts land while things are on their way.
//!
//! It cuts the network, so it only runs in a network of its own, where it has the right to filter:
//!
//! ```sh
//! cargo test -p kr --test cut --no-run
//! sudo unshare -n sh -c "ip link set lo up && exec setpriv --reuid=$(id -u) --regid=$(id -g) \
//!     --clear-groups --inh-caps=+net_admin --ambient-caps=+net_admin -- \
//!     target/debug/deps/cut-<hash> --ignored --nocapture"
//! ```

#![cfg(target_os = "linux")]

mod machine;
mod scripts;

use kr_core::*;
use kr_wire::{Answer, Item, TermSize, What, When};
use machine::{Machine, read, write};
use scripts::script;
use serde_json::json;
use std::collections::HashMap;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};

/// Short enough that nobody notices, and long enough that the connection is given up.
const BLIP: Duration = Duration::from_secs(2);
const OUTAGE: Duration = Duration::from_secs(9);
/// How long anything may take to get there once the network is back.
const BACK: Duration = Duration::from_secs(30);

fn nft(rules: &str) {
    let status = Command::new("nft").arg(rules).status().expect("nft");
    assert!(status.success(), "nft said no to: {rules}");
}

/// Everything between the phone and the machine goes: the direct path and the relay. The pairing
/// server, the port on the phone and the server on the machine stay.
fn cut(relays: &str) {
    nft(&format!(
        "add table inet cut; \
         add chain inet cut out {{ type filter hook output priority 0; }}; \
         add rule inet cut out meta l4proto udp drop; \
         add rule inet cut out tcp dport {{ {relays} }} drop; \
         add rule inet cut out tcp sport {{ {relays} }} drop"
    ));
}

fn mend() {
    nft("delete table inet cut");
}

/// Cuts `after` a moment, looks at what had happened by then, stays cut, mends, and tells the core
/// as a phone's system would. Gives what was seen and when the network came back.
async fn outage<T>(
    core: &Core,
    relay: &str,
    after: Duration,
    held: Duration,
    look: impl FnOnce() -> T,
) -> (T, Instant) {
    sleep(after).await;
    cut(relay);
    sleep(Duration::from_millis(100)).await;
    let seen = look();
    sleep(held).await;
    mend();
    core.network_changed(true);
    (seen, Instant::now())
}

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
    items: Mutex<HashMap<String, Item>>,
    sending: Mutex<Vec<Sending>>,
    drawn: Mutex<Vec<u8>>,
}

impl MachinesListener for Screen {
    fn machines(&self, machines: Vec<MachineCard>) {
        *self.cards.lock().unwrap() = machines;
    }
    fn ask_over(&self, _machine: String, _ask: String, _over: kr_wire::AskOver) {}
}

impl ConversationListener for Screen {
    fn items(&self, items: Vec<Item>, fresh: bool, _older: bool) {
        let mut held = self.items.lock().unwrap();
        if fresh {
            held.clear();
        }
        held.extend(items.into_iter().map(|item| (item.id.clone(), item)));
    }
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
        println!("the terminal said: {text}");
    }
    fn ended(&self) {}
}

impl PairListener for Screen {
    fn step(&self, _step: PairStep) {}
}

impl Screen {
    fn connected(&self) -> bool {
        self.cards.lock().unwrap().first().is_some_and(|c| c.link == MachineLink::Connected)
    }

    fn sessions(&self) -> Vec<kr_wire::Session> {
        self.cards.lock().unwrap().first().map(|c| c.sessions.clone()).unwrap_or_default()
    }

    fn session(&self, id: &str) -> kr_wire::Session {
        self.sessions().into_iter().find(|s| s.id == id).expect("the session")
    }

    /// What an agent asks. The card for a program that waits in its terminal is left out: the fake
    /// Claude Code always waits for its next line.
    fn asks(&self) -> Vec<kr_wire::Ask> {
        let all = self.cards.lock().unwrap().first().map(|c| c.asks.clone()).unwrap_or_default();
        all.into_iter()
            .filter(|ask| !matches!(ask.what, kr_wire::AskWhat::InTerminal { .. }))
            .collect()
    }

    /// How many items of the conversation are this command or message.
    fn said(&self, text: &str) -> usize {
        let items = self.items.lock().unwrap();
        items
            .values()
            .filter(|item| match &item.what {
                What::Ran { title, .. } => title == text,
                What::Said { text: said, .. } => said == text,
                _ => false,
            })
            .count()
    }
}

/// Cuts the network in the middle of a transfer, from its own progress.
struct Cutter {
    relay: String,
    cut: AtomicBool,
}

impl TransferProgress for Cutter {
    fn progress(&self, done: u64, total: u64) -> bool {
        if done > total / 3 && done < total && !self.cut.swap(true, Ordering::SeqCst) {
            cut(&self.relay);
        }
        true
    }
}

async fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let started = Instant::now();
    while !until() {
        assert!(started.elapsed() < BACK, "waited too long for {what}");
        sleep(Duration::from_millis(20)).await;
    }
}

fn setup(folder: String) -> CoreSetup {
    CoreSetup {
        folder,
        phone: "Riley's iPhone".into(),
        system: "iOS 27.2".into(),
        version: "0.1.0 (1)".into(),
    }
}

/// How many sessions the machine has.
fn sessions_there(machine: &Machine) -> usize {
    let mut socket = machine.socket();
    write(&mut socket, &json!({"to": "status"}));
    let got = read(&mut socket).expect("the status");
    let sessions = got["status"]["sessions"].as_array();
    sessions.unwrap_or_else(|| panic!("no list in {got}")).len()
}

/// The phones that the machine has on its list.
fn phones(machine: &Machine) -> Vec<String> {
    let mut socket = machine.socket();
    write(&mut socket, &json!({"to": "call", "call": {"do": "phones"}}));
    let got = read(&mut socket).expect("the list");
    let phones = got["got"]["phones"].as_array().unwrap_or_else(|| panic!("no list in {got}"));
    phones.iter().map(|p| p["id"].as_str().unwrap().to_owned()).collect()
}

fn lines(path: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines().map(str::to_owned).collect()
}

/// The lines that `kr setup` puts into bash's start files. Without them a shell shows no commands.
fn shell_marks(machine: &Machine) {
    let home = &machine.home;
    let root = home.join(".kalareach");
    let marks = script("bash", "marks.bash")
        .replace("{root}", &format!("'{}'", root.display()))
        .replace("{kr}", &format!("'{}/bin/kr'", root.display()))
        .replace("{hides}", "'claude' 'PUSHARY_API_KEY='");
    let write = |file: &str, text: String| std::fs::write(home.join(file), text).expect("written");
    write("marks.bash", marks);
    write(".bashrc", format!("PS1='$ '\nsource '{}/marks.bash'\n", home.display()));
    write(".bash_profile", "source ~/.bashrc\n".to_owned());
}

/// A program that is taken for Claude Code by its name. For each line that it reads, it asks for a
/// permission as Claude Code does, and writes down what it was told.
fn fake_claude(machine: &Machine) -> String {
    let path = machine.home.join("claude");
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, subprocess, sys
# Started once more for the list of its commands.
if len(sys.argv) > 1:
    sys.exit()
for line in sys.stdin:
    n = line.strip()
    if n == "quit":
        break
    event = {{"hook_event_name": "PermissionRequest", "session_id": "cut", "cwd": os.getcwd(),
             "tool_name": "Bash", "tool_input": {{"command": "true " + n}},
             "permission_mode": "default"}}
    said = subprocess.run(["{kr}", "hook", "claude"], input=json.dumps(event),
                          capture_output=True, text=True).stdout.strip()
    with open(os.environ["HOME"] + "/decisions", "a") as f:
        f.write(n + " " + said + "\n")
"#,
        kr = env!("CARGO_BIN_EXE_kr")
    );
    std::fs::write(&path, script).expect("written");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("runnable");
    path.to_string_lossy().into_owned()
}

/// When the cut comes, in milliseconds after the tap. A packet takes 40 each way.
const MS: [u64; 6] = [0, 20, 45, 60, 90, 130];

#[tokio::test(flavor = "multi_thread")]
#[ignore = "cuts the network: run it in a network of its own, as the top of the file says"]
async fn nothing_is_lost_or_done_twice_when_the_network_goes() {
    // This list is the network's own; the one under /sys can be the host's.
    let list = std::fs::read_to_string("/proc/self/net/dev").expect("interfaces");
    let interfaces: Vec<_> =
        list.lines().skip(2).filter_map(|line| Some(line.split_once(':')?.0.trim())).collect();
    assert_eq!(interfaces, ["lo"], "this cuts the network: give it one of its own");

    let delay = ["qdisc", "add", "dev", "lo", "root", "netem", "delay", "40ms", "limit", "100000"];
    assert!(Command::new("tc").args(delay).status().expect("tc").success());
    let mut machine = Machine::start();
    shell_marks(&machine);
    // Both relays' ports: the network goes, not one relay.
    let ports: Vec<&str> = kr_net::testing::local()
        .relay
        .split(',')
        .filter_map(|url| url.rsplit(':').next())
        .collect();
    let relay = &ports.join(", ");

    // Pairing: whenever the network goes, both sides have the other or neither.
    for (round, after) in [0, 90, 180, 260, 340, 420, 500, 700].into_iter().enumerate() {
        let folder = machine.home.join(format!("pair{round}")).to_string_lossy().into_owned();
        let core = Core::new(setup(folder), Arc::new(Keychain::default())).expect("a core");
        let screen = Arc::new(Screen::default());
        let _watch = core.watch_machines(screen.clone());
        core.active(true);
        let (_socket, code) = machine.show_code();
        let pairing = {
            let (core, screen) = (core.clone(), screen.clone());
            tokio::spawn(async move { core.pair(code.link(), screen).await })
        };
        let steps = screen.clone();
        let look = move || steps.cards.lock().unwrap().len();
        outage(&core, relay, Duration::from_millis(after), OUTAGE, look).await;
        let result = timeout(BACK * 2, pairing).await.expect("pairing ends").expect("no panic");
        // What is not sure yet gets sure at the next welcome.
        if !core.machines().is_empty() {
            wait("the machine", || screen.connected()).await;
        }
        sleep(Duration::from_secs(1)).await;
        let there = phones(&machine);
        let here = core.machines().len();
        println!("pairing cut after {after} ms: {result:?}, machine {}, phone {here}", there.len());
        assert_eq!(there.len(), here, "one side has the other alone");
        assert_eq!(result.is_ok(), here == 1, "{result:?}");
        for phone in there {
            machine.remove(&phone);
        }
    }

    let folder = machine.home.join("phone").to_string_lossy().into_owned();
    let core = Core::new(setup(folder.clone()), Arc::new(Keychain::default())).expect("a core");
    let screen = Arc::new(Screen::default());
    let _watch = core.watch_machines(screen.clone());
    core.active(true);
    let (_socket, code) = machine.show_code();
    let id = core.pair(code.link(), screen.clone()).await.expect("paired");
    wait("the machine", || screen.connected()).await;
    let home = machine.home.to_string_lossy().into_owned();

    // Starting a session: one for each tap. The machine may begin what was tapped for a few seconds
    // only, and then nothing may come of it.
    let mut session = String::new();
    for (after, held) in [(0, BLIP), (20, OUTAGE), (60, OUTAGE), (90, BLIP)] {
        wait("the machine", || screen.connected()).await;
        let before: Vec<String> = screen.sessions().into_iter().map(|s| s.id).collect();
        let start = {
            let (core, id, home) = (core.clone(), id.clone(), home.clone());
            tokio::spawn(async move { core.start(id, None, Some(home), false).await })
        };
        let look = || (sessions_there(&machine), start.is_finished());
        let ((there, heard), back) =
            outage(&core, relay, Duration::from_millis(after), held, look).await;
        let done = start.await.expect("no panic");
        let got = there > before.len();
        println!(
            "start cut after {after} ms (started {got}, heard {heard}, answered {}): \
             done {:?} after the network",
            done.is_ok(),
            back.elapsed()
        );
        wait("the machine", || screen.connected()).await;
        sleep(Duration::from_secs(2)).await;
        let new: Vec<String> =
            screen.sessions().into_iter().map(|s| s.id).filter(|id| !before.contains(id)).collect();
        machine.sessions.extend(new.clone());
        match done {
            Ok(started) => {
                assert_eq!(new, std::slice::from_ref(&started), "one tap, one session");
                session = started;
            }
            Err(trouble) => {
                assert_eq!(held, OUTAGE, "{trouble:?}");
                assert_eq!(new.len(), usize::from(got), "a tap that was given up runs no more");
            }
        }
    }
    wait("the machine", || screen.connected()).await;
    let _talk = core.watch_conversation(id.clone(), session.clone(), screen.clone());
    // The shell is at its prompt.
    sleep(Duration::from_secs(1)).await;

    // What the person says runs once, and shows once.
    let log = machine.home.join("log");
    for (round, after) in MS.into_iter().enumerate() {
        wait("the machine", || screen.connected()).await;
        let held = if round % 2 == 0 { BLIP } else { OUTAGE };
        let text = format!("echo say-{round} >> \"$HOME/log\"");
        let front = screen.session(&session).front;
        core.say(id.clone(), session.clone(), front, text.clone(), Vec::new(), When::Queue);
        let look = || {
            let ran = lines(&log).contains(&format!("say-{round}"));
            (ran, screen.sending.lock().unwrap().is_empty())
        };
        let ((ran_then, heard), back) =
            outage(&core, relay, Duration::from_millis(after), held, look).await;
        let began = Instant::now();
        while !(screen.said(&text) > 0 && screen.sending.lock().unwrap().is_empty()) {
            if began.elapsed() >= BACK {
                println!("connected {}", screen.connected());
                println!("log {:?}", lines(&log));
                println!("sending {:?}", screen.sending.lock().unwrap());
                println!("items {:?}", screen.items.lock().unwrap().values().collect::<Vec<_>>());
                println!("sessions {:?}", screen.sessions());
                panic!("the command didn't get there");
            }
            sleep(Duration::from_millis(20)).await;
        }
        println!(
            "say cut after {after} ms for {held:?} (ran {ran_then}, confirmed {heard}): {:?} after",
            back.elapsed()
        );
        sleep(Duration::from_secs(1)).await;
        let ran = lines(&log).iter().filter(|l| **l == format!("say-{round}")).count();
        assert_eq!((ran, screen.said(&text)), (1, 1), "say {round}: ran and shown");
    }

    // kr restarts, for an update say, when it has run a command and the phone hasn't heard so.
    wait("the machine", || screen.connected()).await;
    let text = "echo say-restart >> \"$HOME/log\"".to_owned();
    let front = screen.session(&session).front;
    core.say(id.clone(), session.clone(), front, text, Vec::new(), When::Queue);
    sleep(Duration::from_millis(60)).await;
    cut(relay);
    sleep(Duration::from_millis(500)).await;
    let ran = |log: &std::path::Path| lines(log).iter().filter(|l| *l == "say-restart").count();
    println!(
        "kr restarts (ran {}, confirmed {})",
        ran(&log),
        screen.sending.lock().unwrap().is_empty()
    );
    machine.restart();
    mend();
    core.network_changed(true);
    wait("the confirmation", || screen.sending.lock().unwrap().is_empty()).await;
    sleep(Duration::from_secs(2)).await;
    assert_eq!(ran(&log), 1, "run once, also across the restart");

    // What is typed in the terminal arrives once and in order.
    let size = TermSize { cols: 80, rows: 24 };
    let terminal = core.terminal(id.clone(), session.clone(), size, screen.clone());
    terminal.type_in(b"clear\n".to_vec());
    sleep(Duration::from_secs(2)).await;
    let keys = machine.home.join("keys");
    let mut typed = Vec::new();
    for (round, held) in [BLIP, Duration::from_secs(6)].into_iter().enumerate() {
        wait("the machine", || screen.connected()).await;
        let typing = async {
            for n in 0..20 {
                let line = format!("key-{round}-{n}");
                terminal.type_in(format!("echo {line} >> \"$HOME/keys\"\n").into_bytes());
                sleep(Duration::from_millis(25)).await;
            }
        };
        typed.extend((0..20).map(|n| format!("key-{round}-{n}")));
        let look = || lines(&keys).len();
        let ((), (there, back)) =
            tokio::join!(typing, outage(&core, relay, Duration::from_millis(250), held, look));
        wait("the lines", || lines(&keys).len() >= typed.len()).await;
        println!(
            "typing with {held:?} cut ({there} of {} lines run): all {:?} after",
            typed.len(),
            back.elapsed()
        );
        sleep(Duration::from_secs(1)).await;
        assert_eq!(lines(&keys), typed);
    }

    // An answer counts once.
    let claude = fake_claude(&machine);
    terminal.type_in(format!("{claude}\n").into_bytes());
    wait("Claude Code in front", || screen.session(&session).app.as_deref() == Some("claude"))
        .await;
    let decisions = machine.home.join("decisions");
    for (round, after) in [None, Some(0), Some(30), Some(55), Some(90)].into_iter().enumerate() {
        wait("the machine", || screen.connected()).await;
        terminal.type_in(format!("q{round}\n").into_bytes());
        wait("the question", || screen.asks().len() == 1).await;
        let ask = screen.asks()[0].id.clone();
        // Without a number, the network is gone before the person taps.
        if after.is_none() {
            cut(relay);
        }
        let answer = {
            let (core, id) = (core.clone(), id.clone());
            let allow = Answer::Allow { always: None };
            tokio::spawn(async move { core.answer(id, ask, allow).await })
        };
        let held = if round % 2 == 0 { BLIP } else { OUTAGE };
        let look = || (lines(&decisions).len() > round, answer.is_finished());
        let ((decided_then, heard), back) = match after {
            Some(after) => outage(&core, relay, Duration::from_millis(after), held, look).await,
            None => {
                sleep(held).await;
                let seen = look();
                mend();
                core.network_changed(true);
                (seen, Instant::now())
            }
        };
        let answered = answer.await.expect("no panic");
        println!(
            "answer cut after {after:?} (decided {decided_then}, heard {heard}): {answered:?} {:?} after",
            back.elapsed()
        );
        answered.expect("answered");
        wait("the decision", || lines(&decisions).len() > round).await;
        wait("the question to go", || screen.asks().is_empty()).await;
        sleep(Duration::from_secs(1)).await;
        let decided = lines(&decisions);
        assert_eq!(decided.len(), round + 1, "{decided:?}");
        assert!(decided[round].contains(&format!("q{round} ")), "{decided:?}");
        assert!(decided[round].contains("\"allow\""), "{decided:?}");
    }
    terminal.type_in(b"quit\n".to_vec());

    // Files arrive whole, and once.
    let bytes: Vec<u8> = (0..40_000_000).map(|i| (i % 251) as u8).collect();
    let photo = format!("{folder}/photo.bin");
    std::fs::write(&photo, &bytes).expect("written");
    wait("the machine", || screen.connected()).await;
    let cutter = Arc::new(Cutter { relay: relay.to_string(), cut: false.into() });
    let upload = {
        let (core, id, session) = (core.clone(), id.clone(), session.clone());
        let cutter = cutter.clone();
        tokio::spawn(
            async move { core.upload(id, session, photo, "photo.bin".into(), cutter).await },
        )
    };
    wait("the upload to be cut", || cutter.cut.load(Ordering::SeqCst)).await;
    sleep(OUTAGE).await;
    mend();
    core.network_changed(true);
    let back = Instant::now();
    let file = upload.await.expect("no panic").expect("uploaded").file.path;
    println!("upload cut in the middle: done {:?} after the network", back.elapsed());
    assert!(std::fs::read(&file).expect("on the machine") == bytes);
    let uploads = std::path::Path::new(&file).parent().expect("a folder");
    let copies = std::fs::read_dir(uploads)
        .expect("listed")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| name.contains("photo"))
        .count();
    assert_eq!(copies, 1, "one upload, one file");

    wait("the machine", || screen.connected()).await;
    let cutter = Arc::new(Cutter { relay: relay.to_string(), cut: false.into() });
    let download = {
        let (core, id, file, cutter) = (core.clone(), id.clone(), file.clone(), cutter.clone());
        tokio::spawn(async move { core.download(id, file, cutter).await })
    };
    wait("the download to be cut", || cutter.cut.load(Ordering::SeqCst)).await;
    sleep(OUTAGE).await;
    mend();
    core.network_changed(true);
    let back = Instant::now();
    let here = download.await.expect("no panic").expect("downloaded");
    println!("download cut in the middle: done {:?} after the network", back.elapsed());
    assert!(std::fs::read(here).expect("on the phone") == bytes);
    std::fs::remove_file(&file).expect("removed");

    // A port of the machine works again, and nothing on it came twice.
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
    wait("the machine", || screen.connected()).await;
    let web = core.open_web_app(id.clone(), port).await.expect("opened");
    let url = web.url("/".into());
    let (host, knock) = url.strip_prefix("http://localhost:").unwrap().split_once('/').unwrap();
    let local: u16 = host.parse().unwrap();
    let request = |target: &str, cookie: &str| {
        format!("GET {target} HTTP/1.1\r\nhost: localhost:{local}\r\n{cookie}\r\n")
    };
    let connect =
        async || tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("listens");
    let mut tcp = connect().await;
    tcp.write_all(request(&format!("/{knock}"), "").as_bytes()).await.expect("sent");
    let mut reply = String::new();
    tcp.read_to_string(&mut reply).await.expect("read");
    let given = reply.lines().find_map(|line| line.strip_prefix("set-cookie: ")).expect("a cookie");
    let cookie = format!("cookie: {}\r\n", given.split(';').next().expect("its value"));
    for held in [BLIP, OUTAGE] {
        wait("the machine", || screen.connected()).await;
        let mut tcp = connect().await;
        let first = request("/one", &cookie);
        tcp.write_all(first.as_bytes()).await.expect("sent");
        let mut echoed = vec![0; first.len()];
        tcp.read_exact(&mut echoed).await.expect("came back");
        cut(relay);
        tcp.write_all(b"in flight").await.expect("sent");
        sleep(held).await;
        mend();
        core.network_changed(true);
        // The connection that was open carries on or closes. It never says a thing twice.
        let mut late = Vec::new();
        let mut part = [0; 64];
        while late.len() < b"in flight".len() {
            match timeout(Duration::from_secs(15), tcp.read(&mut part)).await {
                Ok(Ok(read @ 1..)) => late.extend_from_slice(&part[..read]),
                _ => break,
            }
        }
        assert!(b"in flight".starts_with(&late), "{late:?}");
        println!(
            "web with {held:?} cut: {} of 9 bytes came back on the old connection",
            late.len()
        );
        // A new one works.
        let back = Instant::now();
        loop {
            let mut tcp = connect().await;
            let again = request("/two", &cookie);
            tcp.write_all(again.as_bytes()).await.expect("sent");
            let mut echoed = vec![0; again.len()];
            if timeout(Duration::from_secs(5), tcp.read_exact(&mut echoed))
                .await
                .is_ok_and(|read| read.is_ok())
                && echoed == again.as_bytes()
            {
                break;
            }
            assert!(back.elapsed() < BACK, "the port didn't come back");
            sleep(Duration::from_millis(200)).await;
        }
        println!("web: a new connection {:?} later", back.elapsed());
    }

    drop(web);
    core.close(id.clone(), session.clone()).await.expect("closed");
}
