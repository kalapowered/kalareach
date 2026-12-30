// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A computer updates itself hours before a phone does, so a new `kr` has to serve the app of the
//! release before, and a new app an older `kr`. This pairs with one `kr`, does what the apps do,
//! lets that `kr` update itself to another while the phone is connected, and does it all again.
//!
//! The apps' core is the one of the tree that this is built in. `release/test/compat.sh` builds it
//! in the tree of the release before and in the new one, and runs it with:
//!
//! - `KR_FIRST`, the `kr` that the phone pairs with,
//! - `KR_THEN`, the one that it updates itself to: debug builds with `KR_VERSION` set, and
//! - `KR_APP_MAY_BE_REFUSED=1` for an app that a `kr` may turn away when it adds by digits.

#![cfg(target_os = "linux")]

// Not everything that the other tests need.
#[allow(dead_code)]
mod machine;

use kr_core::*;
use kr_net::testing;
use kr_wire::{Answer, TermSize, When};
use machine::{Machine, SOON, Socket, read, write};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::sleep;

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
struct Screen {
    cards: Mutex<Vec<MachineCard>>,
    sending: Mutex<Vec<Sending>>,
    drawn: Mutex<Vec<u8>>,
    account: Mutex<AccountCard>,
    step: Mutex<Option<JoinStep>>,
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
        println!("the terminal said: {text}");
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

impl AccountListener for Screen {
    fn account(&self, account: AccountCard) {
        *self.account.lock().unwrap() = account;
    }
}

impl JoinListener for Screen {
    fn step(&self, step: JoinStep) {
        *self.step.lock().unwrap() = Some(step);
    }
}

impl Screen {
    fn card(&self) -> Option<MachineCard> {
        self.cards.lock().unwrap().first().cloned()
    }

    fn connected(&self) -> bool {
        self.card().is_some_and(|c| c.link == MachineLink::Connected)
    }

    fn session(&self, id: &str) -> Option<kr_wire::Session> {
        self.card()?.sessions.into_iter().find(|s| s.id == id)
    }

    /// What an agent asks. The card for a program that waits in its terminal is left out: the fake
    /// Claude Code always waits for its next line.
    fn asks(&self) -> Vec<kr_wire::Ask> {
        let all = self.card().map(|c| c.asks).unwrap_or_default();
        all.into_iter()
            .filter(|ask| !matches!(ask.what, kr_wire::AskWhat::InTerminal { .. }))
            .collect()
    }

    fn drawn(&self, wanted: &str) -> bool {
        String::from_utf8_lossy(&self.drawn.lock().unwrap()).contains(wanted)
    }
}

async fn wait(what: &str, mut until: impl FnMut() -> bool) {
    let started = Instant::now();
    while !until() {
        assert!(started.elapsed() < SOON, "waited too long for {what}");
        sleep(Duration::from_millis(20)).await;
    }
}

/// The app on one phone. Dropping it closes the app; what it keeps stays.
struct Phone {
    core: Arc<Core>,
    keys: Arc<Keychain>,
    screen: Arc<Screen>,
    folder: String,
    _watches: (Arc<Watch>, Arc<AccountWatch>),
}

impl Phone {
    fn open(home: &Path, name: &str, keys: Arc<Keychain>) -> Phone {
        let folder = home.join(name).to_string_lossy().into_owned();
        let setup = CoreSetup {
            folder: folder.clone(),
            phone: name.into(),
            system: "iOS 27.2".into(),
            version: "0.1.0 (1)".into(),
        };
        let core = Core::new(setup, keys.clone()).expect("a core");
        let screen = Arc::new(Screen::default());
        let watches = (core.watch_machines(screen.clone()), core.watch_account(screen.clone()));
        core.active(true);
        Phone { core, keys, screen, folder, _watches: watches }
    }

    fn key(&self) -> String {
        let bytes = self.keys.load("key".into()).unwrap().expect("a key");
        let key = kr_net::iroh::SecretKey::from_bytes(&bytes.try_into().expect("32 bytes"));
        key.public().to_string()
    }

    async fn sign_in(&self) {
        self.core.send_code(EMAIL.into()).await.expect("a code is mailed");
        self.core.sign_in(EMAIL.into(), testing::CODE.into()).await.expect("signed in");
    }

    fn computer(&self) -> Option<AccountDevice> {
        self.screen.account.lock().unwrap().devices.iter().find(|d| d.computer).cloned()
    }

    fn step(&self) -> Option<JoinStep> {
        self.screen.step.lock().unwrap().clone()
    }
}

/// The computer: a home with an installed `kr` in it, a terminal app that runs what it is asked to
/// show, and a program that is taken for Claude Code by its name.
fn computer(first: &Path) -> (Machine, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let home = PathBuf::from(format!("/tmp/kr-compat-{}", std::process::id()));
    let apps = home.join("apps");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::create_dir_all(home.join(".kalareach")).unwrap();
    let run = |path: &Path, text: String| {
        std::fs::write(path, text).expect("written");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("runnable");
    };
    // Called as `xterm -e kr window …`.
    let asked = home.join("windows").display().to_string();
    run(
        &apps.join("xterm"),
        format!(
            "#!/bin/sh\nshift\necho \"$*\" >> '{asked}'\n\
             sleep 300 | script -qfec \"exec $*\" /dev/null >/dev/null 2>&1 &\n"
        ),
    );
    std::fs::write(home.join(".kalareach/terminal"), "xterm").unwrap();
    let installed = home.join(".kalareach/bin/kr");
    run(
        &home.join("claude"),
        format!(
            r#"#!/usr/bin/env python3
import json, os, subprocess, sys
# Started once more for the list of its commands.
if len(sys.argv) > 1:
    sys.exit()
for line in sys.stdin:
    n = line.strip()
    if n == "quit":
        break
    event = {{"hook_event_name": "PermissionRequest", "session_id": "compat", "cwd": os.getcwd(),
             "tool_name": "Bash", "tool_input": {{"command": "true " + n}},
             "permission_mode": "default"}}
    said = subprocess.run(["{kr}", "hook", "claude"], input=json.dumps(event),
                          capture_output=True, text=True).stdout.strip()
    with open(os.environ["HOME"] + "/decisions", "a") as f:
        f.write(n + " " + said + "\n")
"#,
            kr = installed.display()
        ),
    );
    install(&home, first);
    let mut main = Command::new(&installed);
    main.env_clear();
    for (name, value) in machine::kr(&home).get_envs() {
        main.envs(value.map(|value| (name, value)));
    }
    let path = std::env::var("PATH").unwrap_or_default();
    main.env("PATH", format!("{}:{path}", apps.display())).env("DISPLAY", ":99");
    // It never looks for a newer kr by itself: nothing answers there.
    main.env("KR_DOWNLOADS", "http://127.0.0.1:9");
    (Machine::run(home.clone(), main), home)
}

fn version(program: &Path) -> String {
    let said = Command::new(program).arg("--version").output().expect("kr runs").stdout;
    let said = String::from_utf8(said).expect("text");
    said.split_whitespace().nth(1).expect("a version").to_owned()
}

/// What `kr update` leaves: the version in a folder of its own, and `bin/kr` pointing at it.
fn install(home: &Path, program: &Path) -> PathBuf {
    let root = home.join(".kalareach");
    let folder = root.join("versions").join(version(program));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::copy(program, folder.join("kr")).expect("copied");
    let new = root.join("bin/kr.new");
    std::os::unix::fs::symlink(folder.join("kr"), &new).expect("linked");
    std::fs::rename(new, root.join("bin/kr")).expect("in place");
    folder.join("kr")
}

/// Installs the other `kr` and waits until the main process runs it, as after `kr update`.
async fn update(home: &Path, to: &Path) {
    let installed = install(home, to).canonicalize().expect("there");
    let pid = std::fs::read_to_string(home.join(".kalareach/run/update.pid")).expect("its number");
    let pid: i32 = pid.trim().parse().expect("a number");
    // SAFETY: a plain system call, with the number of our own child.
    unsafe { libc::kill(pid, libc::SIGHUP) };
    let exe = format!("/proc/{pid}/exe");
    wait("the new kr", || std::fs::read_link(&exe).is_ok_and(|exe| exe == installed)).await;
}

fn ask(machine: &Machine, to: Value) -> Value {
    let mut socket = machine.socket();
    write(&mut socket, &to);
    read(&mut socket).expect("an answer")
}

fn paired_phones(machine: &Machine) -> usize {
    ask(machine, json!({"to": "status"}))["status"]["phones"].as_array().expect("a list").len()
}

/// What `kr pair` says next, of the kinds that are asked for.
fn news(socket: &mut Socket, wanted: &[&str]) -> Value {
    loop {
        let news = read(socket).expect("news from kr pair")["news"].clone();
        if wanted.iter().any(|kind| news["news"] == *kind) {
            return news;
        }
    }
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// Another phone of the person finds the computer in the account's list and adds it, with a person
/// at both who compares the digits. Then the first phone removes it.
async fn sign_in_list(machine: &Machine, first: &Phone, home: &Path, round: u32) {
    let computer = first.computer().expect("the computer in the list").id;
    let other = Phone::open(home, &format!("Other {round}"), Arc::default());
    other.sign_in().await;
    wait("the computer in the other list", || other.computer().is_some()).await;
    let mut pair = machine.show_code().0;
    let joining = other.core.add_computer(computer, other.screen.clone());
    let shown = news(&mut pair, &["compare", "note", "trouble", "failed"]);
    if shown["news"] != "compare" {
        // A kr that asks more of a phone than this app can do says so, and the code still works.
        // Only the script knows whether this app is one of those that may be turned away.
        let text = shown["text"].as_str().expect("why");
        let may = std::env::var("KR_APP_MAY_BE_REFUSED").is_ok_and(|may| may == "1");
        assert!(may && text.contains("scan the code"), "this app must be added: {text}");
        println!("  NOT ADDED by digits: {text}");
        joining.stop();
        return;
    }
    let digits = shown["digits"].as_str().expect("digits").to_owned();
    wait("the numbers", || matches!(other.step(), Some(JoinStep::Pick { .. }))).await;
    joining.pick(format!("{} {}", &digits[..3], &digits[3..]));
    // A newer kr then asks for two digits that the phone shows. An older one asks for a yes.
    pair.set_read_timeout(Some(Duration::from_secs(3))).expect("set");
    let asks = read(&mut pair).is_some_and(|said| said["news"]["news"] == "type");
    pair.set_read_timeout(Some(SOON)).expect("set");
    if asks {
        // Read from the step's text, because the app before has no such step.
        let two = || {
            let step = format!("{:?}", other.step());
            let after = step.split_once("Digits { digits: \"")?.1;
            Some(after.split_once('"')?.0.to_owned())
        };
        wait("the two digits", || two().is_some()).await;
        write(&mut pair, &json!({"to": "confirm", "digits": two().expect("shown")}));
    } else {
        write(&mut pair, &json!({"to": "confirm", "yes": true}));
    }
    let ended = |step| matches!(step, Some(JoinStep::Done { .. } | JoinStep::Failed { .. }));
    wait("the comparison", || ended(other.step())).await;
    assert!(matches!(other.step(), Some(JoinStep::Done { .. })), "{:?}", other.step());
    wait("the computer to connect", || other.screen.connected()).await;
    assert_eq!(paired_phones(machine), 2);
    println!("  ADDED by digits");
    first.core.remove_device(other.key()).await.expect("removed");
    wait("the computer to forget it", || paired_phones(machine) == 1).await;
}

/// Everything that the apps do, once. Gives the session that stays open.
async fn everything(
    machine: &mut Machine,
    home: &Path,
    phone: Phone,
    id: &str,
    round: u32,
) -> (Phone, String) {
    wait("the computer", || phone.screen.connected()).await;
    let folder = home.to_string_lossy().into_owned();
    let mut started = Vec::new();
    for window in [false, true] {
        let session = phone.core.start(id.into(), None, Some(folder.clone()), window).await;
        let session = session.unwrap_or_else(|why| panic!("start, window {window}: {why:?}"));
        machine.sessions.push(session.clone());
        wait("the session", || phone.screen.session(&session).is_some()).await;
        started.push(session);
    }
    assert_eq!(lines(&home.join("windows")).len() as u32, round, "one window each time");
    let [plain, windowed] = [started[0].clone(), started[1].clone()];
    println!("  started, with a window and without");

    // Typing, in the terminal and in the box under the conversation.
    let size = TermSize { cols: 80, rows: 24 };
    let terminal = phone.core.terminal(id.into(), plain.clone(), size, phone.screen.clone());
    terminal.type_in(b"KEPT=held; echo typed-$((40+2))\n".to_vec());
    wait("the output", || phone.screen.drawn("typed-42")).await;
    let _talk = phone.core.watch_conversation(id.into(), plain.clone(), phone.screen.clone());
    let said = format!("echo said-{round} >> \"$HOME/said\"");
    let front = phone.screen.session(&plain).expect("the session").front;
    phone.core.say(id.into(), plain.clone(), front, said, Vec::new(), When::Queue);
    let word = format!("said-{round}");
    wait("what was said", || lines(&home.join("said")).contains(&word)).await;
    wait("its confirmation", || phone.screen.sending.lock().unwrap().is_empty()).await;
    println!("  typed and sent");

    // Questions: answered from the list, from a notification with the app open and with it closed.
    let claude = home.join("claude").to_string_lossy().into_owned();
    terminal.type_in(format!("{claude}\n").into_bytes());
    let mut screens = Some((terminal, _talk));
    let app = |screen: &Screen| screen.session(&plain).and_then(|s| s.app);
    wait("Claude Code in front", || app(&phone.screen).as_deref() == Some("claude")).await;
    let decisions = home.join("decisions");
    let mut phone = Some(phone);
    for how in ["list", "note", "closed"] {
        let open = phone.as_ref().expect("open");
        // The card drops an answered question a moment after the program has its answer.
        wait("no question left", || open.screen.connected() && open.screen.asks().is_empty()).await;
        if let Some((terminal, _)) = &screens {
            terminal.type_in(format!("{how}-{round}\n").into_bytes());
        }
        wait("the question", || open.screen.asks().len() == 1).await;
        let asked = open.screen.asks()[0].id.clone();
        let allow = Answer::Allow { always: None };
        let note = || {
            let what = json!({"is": "permission", "ask": asked});
            let note = json!({"machine": id, "session": plain, "at": 0, "title": "Claude Code",
                              "body": "true", "what": what});
            serde_json::from_value::<kr_wire::push::Note>(note).expect("a note")
        };
        let before = lines(&decisions).len();
        match how {
            "list" => open.core.answer(id.into(), asked.clone(), allow).await.expect("answered"),
            "note" => {
                answer_from_push(note(), allow, 15, open.keys.clone()).await.expect("answered");
            }
            _ => {
                let closed = phone.take().expect("open");
                let (keys, name) = (closed.keys.clone(), closed.folder.clone());
                closed.core.active(false);
                screens = None;
                drop(closed);
                answer_from_push(note(), allow, 15, keys.clone()).await.expect("answered");
                let name = Path::new(&name).file_name().expect("a name").to_string_lossy();
                phone = Some(Phone::open(home, &name, keys));
            }
        }
        wait("the decision", || lines(&decisions).len() > before).await;
        let decided = lines(&decisions).pop().expect("one");
        assert!(decided.starts_with(&format!("{how}-{round} ")), "{decided}");
        assert!(decided.contains("\"allow\""), "{decided}");
        println!("  answered: {how}");
    }
    let phone = phone.expect("open");
    wait("the computer", || phone.screen.connected()).await;
    wait("no question left", || phone.screen.asks().is_empty()).await;
    let terminal = phone.core.terminal(id.into(), plain.clone(), size, phone.screen.clone());
    terminal.type_in(b"quit\n".to_vec());
    // The computer has to have seen it go. A kr that restarts before that finds another program in
    // front than the phone does, and the app rightly drops what is typed for the one that left.
    wait("the shell again", || app(&phone.screen).as_deref() == Some("shell")).await;

    // Files, both ways.
    let bytes: Vec<u8> = (0..2_000_000).map(|i| (i % 251) as u8).collect();
    let photo = format!("{}/photo.bin", phone.folder);
    std::fs::write(&photo, &bytes).expect("written");
    let sent = phone
        .core
        .upload(id.into(), plain.clone(), photo, "photo.bin".into(), phone.screen.clone())
        .await
        .expect("uploaded");
    assert!(std::fs::read(&sent.file.path).expect("on the computer") == bytes);
    let here = phone
        .core
        .download(id.into(), sent.file.path.clone(), phone.screen.clone())
        .await
        .expect("downloaded");
    assert!(std::fs::read(here).expect("on the phone") == bytes);
    phone.core.folders(id.into(), String::new()).await.expect("folders");
    println!("  files");

    web_page(&phone, id).await;
    println!("  web page");

    let name = format!("Attic {round}");
    phone.core.rename_machine(id.into(), name.clone()).await.expect("renamed");
    wait("the new name", || phone.screen.card().is_some_and(|c| c.machine.name == name)).await;
    let listed = phone.core.phones(id.into()).await.expect("phones");
    assert!(listed.len() == 1 && listed[0].this, "{listed:?}");
    println!("  settings and the list of phones");

    phone.core.close(id.into(), windowed.clone()).await.expect("closed");
    wait("the session to go", || phone.screen.session(&windowed).is_none()).await;
    machine.sessions.retain(|s| s != &windowed);
    (phone, plain)
}

async fn web_page(phone: &Phone, id: &str) {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a port");
    let port = server.local_addr().expect("bound").port();
    let serving = tokio::spawn(async move {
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
    let web = phone.core.open_web_app(id.into(), port).await.expect("opened");
    let url = web.url("/".into());
    let (local, knock) = url.strip_prefix("http://localhost:").unwrap().split_once('/').unwrap();
    let local: u16 = local.parse().unwrap();
    let connect =
        async || tokio::net::TcpStream::connect(("127.0.0.1", local)).await.expect("listens");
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
    web.stop();
    serving.abort();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes two builds of kr: see release/test/compat.sh"]
async fn the_app_works_with_a_kr_that_updates_under_it() {
    let program = |name: &str| PathBuf::from(std::env::var_os(name).expect(name));
    let (first, then) = (program("KR_FIRST"), program("KR_THEN"));
    let (mut machine, home) = computer(&first);
    println!("kr {}, then kr {}", version(&first), version(&then));

    let phone = Phone::open(&home, "phone", Arc::default());
    let (_socket, code) = machine.show_code();
    let id = phone.core.pair(code.link(), phone.screen.clone()).await.expect("paired");
    println!("  paired");
    for to in [
        json!({"to": "sign_in", "email": EMAIL}),
        json!({"to": "sign_in_code", "email": EMAIL, "code": testing::CODE}),
    ] {
        let said = ask(&machine, to);
        assert_eq!(said["got"]["got"], "done", "{said}");
    }
    phone.sign_in().await;

    let (phone, kept) = everything(&mut machine, &home, phone, &id, 1).await;
    sign_in_list(&machine, &phone, &home, 1).await;
    println!("  sign-in list");

    // An update while the phone is connected and a session is open.
    let terminal = phone.core.terminal(
        id.clone(),
        kept.clone(),
        TermSize { cols: 80, rows: 24 },
        phone.screen.clone(),
    );
    update(&home, &then).await;
    println!("kr updated itself");
    terminal.type_in(b"echo $KEPT-$((6+1))\n".to_vec());
    wait("the session from before", || phone.screen.drawn("held-7")).await;
    drop(terminal);
    wait("the computer again", || phone.screen.connected()).await;

    let (phone, plain) = everything(&mut machine, &home, phone, &id, 2).await;
    phone.core.refresh_account().await.expect("listed");
    sign_in_list(&machine, &phone, &home, 2).await;
    println!("  sign-in list");
    for session in [kept, plain] {
        phone.core.close(id.clone(), session.clone()).await.expect("closed");
        wait("the session to go", || phone.screen.session(&session).is_none()).await;
        machine.sessions.retain(|s| s != &session);
    }

    // Removed at the computer, the phone hears it.
    let pairing = ask(&machine, json!({"to": "status"}));
    let pairing = pairing["status"]["phones"][0]["id"].as_str().expect("a pairing").to_owned();
    machine.remove(&pairing);
    wait("the removal", || phone.screen.card().is_some_and(|c| c.link == MachineLink::Removed))
        .await;
    println!("  removed");
}
