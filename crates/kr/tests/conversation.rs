// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a phone sees of a real shell: an item for each command and nothing else, full screens as
//! text, nano, a REPL, web apps, files and questions. It runs with the login shell of the account, so that zsh,
//! bash and fish can each be tried. `KR_CLOCK_SECS` sets how long the prompt's clock runs.

#![cfg(unix)]

// The other tests use the rest of it.
#[allow(dead_code)]
mod machine;
mod names;
mod plugin;
mod port;
mod scripts;

#[cfg(unix)]
mod late;
#[cfg(unix)]
mod silent;

use kr_core::*;
use kr_wire::{
    Answer, AskOver, AskWhat, Does, Item, RunState, ScreenText, Session, SessionKind, SessionState,
    TermSize, What, When,
};
use machine::{Machine, SOON};
use scripts::script;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
struct Phone {
    cards: Mutex<Vec<MachineCard>>,
    /// By place.
    items: Mutex<BTreeMap<u64, Item>>,
    session: Mutex<Option<Session>>,
    screen: Mutex<Option<ScreenText>>,
    /// What stood under that screen, one after the other.
    under: Mutex<Vec<String>>,
    /// What its terminal was given to draw.
    drawn: Mutex<Vec<u8>>,
    /// What wasn't sent, by its id and why, while a test expects that.
    refused: Mutex<Option<Vec<(String, String)>>>,
    /// How many messages show as failed now.
    failed: Mutex<usize>,
    /// How the questions ended that somebody answered, by their ids.
    over: Mutex<Vec<(String, AskOver)>>,
    /// The ids of those that ended without an answer.
    gone: Mutex<Vec<String>>,
    /// The session is closed, and its screen with what stood in it.
    ended: Mutex<bool>,
}

impl MachinesListener for Phone {
    fn machines(&self, machines: Vec<MachineCard>) {
        *self.cards.lock().unwrap() = machines;
    }
    fn ask_over(&self, _machine: String, ask: String, over: AskOver) {
        // One whose place another took is gone, and may be so only after that one was answered.
        match over {
            AskOver::Answered { .. } => self.over.lock().unwrap().push((ask, over)),
            _ => self.gone.lock().unwrap().push(ask),
        }
    }
}

impl ConversationListener for Phone {
    fn items(&self, items: Vec<Item>, fresh: bool, _older: bool) {
        let mut all = self.items.lock().unwrap();
        if fresh {
            all.clear();
        }
        for item in items {
            // A row that waited moves when its command starts.
            all.retain(|_, old| old.id != item.id);
            all.insert(item.place, item);
        }
    }
    fn sending(&self, sending: Vec<Sending>) {
        *self.failed.lock().unwrap() = sending.iter().filter(|s| s.failed.is_some()).count();
        let mut failed =
            sending.iter().filter_map(|s| Some((s.id.clone(), s.failed.as_ref()?.text.clone())));
        match &mut *self.refused.lock().unwrap() {
            Some(refused) => refused.extend(failed),
            None => assert_eq!(failed.next(), None, "not sent"),
        }
    }
    fn session(&self, session: Session) {
        *self.session.lock().unwrap() = Some(session);
    }
    fn screen(&self, screen: Option<ScreenText>) {
        self.under.lock().unwrap().extend(screen.iter().map(|screen| screen.status.clone()));
        *self.screen.lock().unwrap() = screen;
    }
    fn link(&self, _link: MachineLink) {}
    fn ended(&self) {
        *self.ended.lock().unwrap() = true;
    }
}

impl TransferProgress for Phone {
    fn progress(&self, _done: u64, _total: u64) -> bool {
        true
    }
}

impl PairListener for Phone {
    fn step(&self, _step: PairStep) {}
}

impl TerminalScreen for Phone {
    fn clear(&self) {}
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

async fn wait<T>(what: &str, mut until: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = until() {
            return found;
        }
        assert!(started.elapsed() < SOON, "waited too long for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

const GROUND: &str = r#"
import os, termios, tty
before = termios.tcgetattr(0)
tty.setraw(0)
os.write(1, b"\x1b]11;?\x07")
answer = b""
while not answer.endswith(b"\x07"):
    answer += os.read(0, 1)
termios.tcsetattr(0, termios.TCSADRAIN, before)
print(answer[5:-1].decode())
"#;

/// As `sudo` asks where it shows a star for each letter: it reads key by key.
const STARS: &str = r#"
import os, subprocess, sys, termios
if sys.argv[1:] == ["child"]:
    # What `sudo` runs may read the same way, and that is no question for a password.
    program = open(__file__).read()
    sys.exit(subprocess.run([sys.executable, "-c", program]).returncode)
before = termios.tcgetattr(0)
now = termios.tcgetattr(0)
now[3] &= ~(termios.ECHO | termios.ICANON | termios.IEXTEN)
termios.tcsetattr(0, termios.TCSADRAIN, now)
os.write(1, b"[sudo] password: ")
typed = b""
while (key := os.read(0, 1)) not in (b"\r", b"\n"):
    typed = b"" if key == b"\x15" else typed + key
    os.write(1, b"" if key == b"\x15" else b"*")
termios.tcsetattr(0, termios.TCSADRAIN, before)
print("\ngot", len(typed))
"#;

const WEB: &str = r#"
import http.server, socketserver, sys
at = ("127.0.0.1", int(sys.argv[1]))
with socketserver.TCPServer(at, http.server.SimpleHTTPRequestHandler) as server:
    print("http://127.0.0.1:%d/" % at[1])
    server.serve_forever()
"#;

/// A question with a menu, as `npm create` asks it: the arrows move, Enter takes.
const MENU: &str = r#"
import os, tty, termios
items, at = ["one", "two", "three"], 0
before = termios.tcgetattr(0)
tty.setcbreak(0)
while True:
    print("\r> " + items[at] + "   ", end="", flush=True)
    key = os.read(0, 16)
    if key.endswith(b"A"): at = max(at - 1, 0)
    elif key.endswith(b"B"): at = min(at + 1, 2)
    elif key == b"\n": break
termios.tcsetattr(0, termios.TCSADRAIN, before)
print("\npicked " + items[at])
"#;

/// A program that a plugin file calls an agent, and that keeps what it was told.
/// What goes by the name of `ssh`: a password, and then lines that it reads itself.
const REMOTE: &str = "import getpass\ngetpass.getpass('Password: ')\ninput('remote$ ')\n";

const ECHO: &str = r#"#!/usr/bin/env python3
import sys
print("echo agent ready", flush=True)
for line in sys.stdin:
    with open("got.txt", "a") as got:
        got.write(line)
    if line.strip() == "tidy up":
        print("Delete the drafts? [y/N] ", end="", flush=True)
        print("answered", sys.stdin.readline().strip(), flush=True)
    print("noted", flush=True)
with open("got.txt", "a") as got:
    got.write("left by itself\n")
"#;

struct Shell {
    core: Arc<Core>,
    keys: Arc<Keychain>,
    phone: Arc<Phone>,
    machine: String,
    session: String,
    /// What the session is called while nothing runs in it.
    name: String,
}

/// A test that failed says what the phone had then.
impl Drop for Shell {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        eprintln!("session: {:?}", self.phone.session.lock());
        eprintln!("screen: {:?}", self.phone.screen.lock());
        eprintln!("questions that are over: {:?}", self.phone.over.lock());
        let Ok(items) = self.phone.items.lock() else { return };
        for item in items.values().skip(items.len().saturating_sub(6)) {
            let mut said = format!("{:?}", item.what);
            if let Some((end, _)) = said.char_indices().nth(1500) {
                said.truncate(end);
            }
            eprintln!("{}: {said}", item.id);
        }
    }
}

/// What a command's item said once it was done.
#[derive(Debug)]
struct Done {
    id: String,
    state: RunState,
    output: String,
    exit: Option<i32>,
    more: bool,
}

impl Shell {
    fn now(&self) -> Session {
        self.phone.session.lock().unwrap().clone().expect("the session")
    }

    fn items(&self) -> Vec<Item> {
        self.phone.items.lock().unwrap().values().cloned().collect()
    }

    fn say(&self, text: &str, files: Vec<Attachment>) {
        let front = self.now().front;
        let (machine, session) = (self.machine.clone(), self.session.clone());
        self.core.say(machine, session, front, text.to_owned(), files, When::Queue);
    }

    /// What the computer says to words that it doesn't take. The message is deleted then.
    async fn refused(
        &self,
        talk: &Arc<Conversation>,
        front: u64,
        text: &str,
        files: Vec<Attachment>,
    ) -> String {
        *self.phone.refused.lock().unwrap() = Some(Vec::new());
        let (machine, session) = (self.machine.clone(), self.session.clone());
        self.core.say(machine, session, front, text.to_owned(), files, When::Queue);
        let refusal = || self.phone.refused.lock().unwrap().as_ref()?.first().cloned();
        let (said, why) = wait("the refusal", refusal).await;
        talk.cancel(said);
        wait("no message", || (*self.phone.failed.lock().unwrap() == 0).then_some(())).await;
        *self.phone.refused.lock().unwrap() = None;
        why
    }

    async fn button(&self, command: &str, value: Option<&str>) {
        // As a person can only tap what is there, and by then the phone knows what is in front.
        self.offers(command).await;
        let front = self.now().front;
        let (machine, session) = (self.machine.clone(), self.session.clone());
        let value = value.map(str::to_owned);
        let ran = self.core.run(machine, session, front, command.to_owned(), value).await;
        assert!(ran.is_ok(), "{command}: {ran:?} with {}", self.screen());
    }

    /// In the terminal, what was half typed stands at the prompt again, below what has run since.
    async fn stands_again(&self, typed: &str, below: &str) {
        wait(typed, || {
            let drawn = self.phone.drawn.lock().unwrap();
            let drawn = String::from_utf8_lossy(&drawn);
            let stands = drawn.rfind(typed)?;
            // zsh draws it before our hook runs, and what is typed until then isn't added to it.
            let ready = self.name != "zsh" || drawn[stands..].contains("\x1b]133;B;");
            (drawn.rfind(below)? < stands && ready).then_some(())
        })
        .await;
    }

    /// What the phone shows of the program and of the session, for a wait that fails.
    fn screen(&self) -> String {
        let screen = self.phone.screen.lock().unwrap().clone();
        let screen = screen.map(|screen| (screen.title, screen.status, screen.rows));
        let items = self.items();
        let last = &items[items.len().saturating_sub(3)..];
        format!("{screen:?}\nthe session: {:?}\nthe last items: {last:?}", self.now())
    }

    /// A line for behind what runs, and Stop a moment later. On a busy machine the Stop can be there
    /// before that line, which is refused then.
    async fn say_and_stop(&self, line: &str) {
        *self.phone.refused.lock().unwrap() = Some(Vec::new());
        self.say(line, Vec::new());
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.press("ctrl+c");
    }

    fn press(&self, key: &str) {
        let front = self.now().front;
        let (machine, session) = (self.machine.clone(), self.session.clone());
        self.core.press(machine, session, front, vec![key.to_owned()]);
    }

    /// The item of the command line `title`, once it is no longer running.
    async fn done(&self, title: &str) -> Done {
        wait(title, || {
            self.items().into_iter().rev().find_map(|item| match item.what {
                What::Ran { title: found, state, output, exit, more, .. }
                    if found == title && !matches!(state, RunState::Running | RunState::Open) =>
                {
                    Some(Done { id: item.id, state, output: plain(&output), exit, more })
                }
                _ => None,
            })
        })
        .await
    }

    async fn run(&self, line: &str) -> Done {
        let done = self.run_inside(line).await;
        self.back().await;
        done
    }

    /// Like `run`, also in a shell that runs inside the session's.
    async fn run_inside(&self, line: &str) -> Done {
        self.say(line, Vec::new());
        self.done(line).await
    }

    /// Until nothing is in front of the shell any more, which the phone hears a moment after the
    /// command's end.
    async fn back(&self) {
        wait("the shell", || (self.now().title == "Terminal").then_some(())).await;
    }

    /// Says a line that starts a program, and waits until the phone hears that it is in front. An
    /// answer sent before that is refused as meant for the shell.
    async fn start_program(&self, line: &str) {
        let before = self.now().front;
        self.say(line, Vec::new());
        wait("the program", || (self.now().front != before).then_some(())).await;
    }

    /// Until the command of this line shows as open and waiting, and the session as idle.
    async fn open(&self, line: &str) {
        wait(&format!("{line} open"), || {
            let open = self.items().into_iter().rev().find_map(|item| match item.what {
                What::Ran { title, state, .. } if title == line => Some(state == RunState::Open),
                _ => None,
            });
            (open == Some(true) && self.now().state == SessionState::Idle).then_some(())
        })
        .await
    }

    /// Until the command of this line asks for a password. The number of the question.
    async fn asks(&self, line: &str) -> u64 {
        wait(&format!("{line} asking"), || {
            let now = self.now();
            let open = self.items().into_iter().rev().find_map(|item| match item.what {
                What::Ran { title, state, .. } if title == line => Some(state == RunState::Open),
                _ => None,
            });
            // Working, to an app from before the password line.
            let waits = matches!(now.state, SessionState::Working { .. })
                && now.line == "Waits for a password";
            now.password.filter(|_| waits && open == Some(true))
        })
        .await
    }

    async fn password(&self, question: u64, text: &str) -> Result<(), Trouble> {
        let (machine, session) = (self.machine.clone(), self.session.clone());
        self.core.password(machine, session, question, text.to_owned()).await
    }

    async fn kind(&self, kind: SessionKind) {
        wait(&format!("{kind:?}"), || (self.now().kind == kind).then_some(())).await;
    }

    /// The screen once one of its rows holds `wanted`.
    async fn shows(&self, wanted: &str) -> ScreenText {
        let started = Instant::now();
        loop {
            let screen = self.phone.screen.lock().unwrap().clone();
            if let Some(screen) = &screen
                && screen.rows.iter().any(|row| plain(row).contains(wanted))
            {
                return screen.clone();
            }
            // What was there instead says why.
            assert!(
                started.elapsed() < SOON,
                "waited too long for {wanted:?} on the screen: {}",
                self.screen()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn upload(&self, from: &Path, name: &str) -> Attachment {
        let (machine, session) = (self.machine.clone(), self.session.clone());
        let from = from.to_string_lossy().into_owned();
        let upload = self.core.upload(machine, session, from, name.into(), self.phone.clone());
        upload.await.expect("uploaded")
    }

    async fn offers(&self, command: &str) {
        wait(command, || self.now().commands.iter().any(|c| c.id == command).then_some(())).await;
    }

    /// At the prompt again, with the buttons of a shell.
    async fn prompt(&self) {
        self.back().await;
        self.kind(SessionKind::Shell).await;
        self.offers("shell/clear").await;
        // All that is there already while the shell reads its start files, and takes no line yet. It
        // looks at rest then too, between two programs.
        let mut since = Instant::now();
        wait("the prompt", || {
            if matches!(self.now().state, SessionState::Working { .. }) {
                since = Instant::now();
            }
            (since.elapsed() > Duration::from_millis(500)).then_some(())
        })
        .await;
    }
}

/// The files under `folder` that hold these bytes.
fn holding(folder: &Path, bytes: &[u8]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            found.extend(holding(&entry.path(), bytes));
        } else if kind.is_file()
            && std::fs::read(entry.path())
                .is_ok_and(|all| all.windows(bytes.len()).any(|part| part == bytes))
        {
            found.push(entry.path());
        }
    }
    found
}

/// The text without colours.
fn plain(styled: &str) -> String {
    let mut out = String::new();
    let mut rest = styled;
    while let Some(at) = rest.find('\x1b') {
        out.push_str(&rest[..at]);
        rest = rest[at..].split_once('m').map_or("", |(_, after)| after);
    }
    out + rest
}

/// The lines that `kr setup` puts into the start files, without the rest of what it does.
fn start_files(home: &Path) {
    let root = home.join(".kalareach");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.join(".config/fish/conf.d")).unwrap();
    let (quoted, kr) = (format!("'{}'", root.display()), format!("'{}/bin/kr'", root.display()));
    let marks = [
        ("marks.zsh", script("zsh", "marks.zsh")),
        ("marks.bash", script("bash", "marks.bash")),
        ("marks.fish", script("fish", "marks.fish")),
    ];
    for (name, script) in marks {
        let hides = "'claude' 'PUSHARY_API_KEY=' 'codex' 'PUSHARY_API_KEY=' 'other' 'OTHER_KEY='";
        let script =
            script.replace("{root}", &quoted).replace("{kr}", &kr).replace("{hides}", hides);
        std::fs::write(home.join(name), script).unwrap();
    }
    let at = home.display();
    let write = |file: &str, lines: String| std::fs::write(home.join(file), lines).unwrap();
    let alias = "alias greet='echo hello from an alias'";
    // Each also has one that no other shell knows.
    write(
        ".zshrc",
        format!(
            "PROMPT='$ '\nHISTFILE=~/.zsh_history\n{alias}\nalias only_zsh=true\n\
             [[ -z $NESTED ]] || {{ alias only_nested=true; path+=(/nested); }}\n\
             # >>> KalaReach: ours\nsource '{at}/marks.zsh'\n# <<< KalaReach\n"
        ),
    );
    write(
        ".bashrc",
        format!(
            "PS1='$ '\n{alias}\nalias only_bash=true\n\
             [ -z \"$NESTED\" ] || {{ alias only_nested=true; PATH=$PATH:/nested; }}\n\
             # >>> KalaReach: ours\nsource '{at}/marks.bash'\n# <<< KalaReach\n"
        ),
    );
    write(".bash_profile", "source ~/.bashrc\n".to_owned());
    let fish = format!(
        "set fish_greeting\n{alias}\nalias only_fish=true\n\
         if set -q NESTED; alias only_nested=true; set -a PATH /nested; end\n"
    );
    write(".config/fish/config.fish", fish);
    let ours = format!("# >>> KalaReach: ours\nsource '{at}/marks.fish'\n# <<< KalaReach\n");
    write(".config/fish/conf.d/kalareach.fish", ours);
    // The history says how much it is used.
    // `only_nested` as well, so that it would count if it were taken for the session's own.
    write(".zsh_history", ": 1:0;greet\n: 1:0;only_nested\n".repeat(3));
    write(".bash_history", "greet\nonly_nested\n".repeat(3));
    // fish 3 would have Python read all manual pages at its first start where the second is missing.
    std::fs::create_dir_all(home.join(".local/share/fish/generated_completions")).unwrap();
    write(".local/share/fish/fish_history", "- cmd: greet\n- cmd: only_nested\n".repeat(3));
    // What the lines call to hand the aliases over.
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_kr"), root.join("bin/kr")).unwrap();
}

/// A machine with a phone that follows a new session in it, in the folder `work`.
async fn start(machine: &mut Machine) -> (Shell, Arc<Conversation>, Box<dyn std::any::Any>) {
    start_app(machine, None).await
}

/// The same with this app started in it.
async fn start_app(
    machine: &mut Machine,
    app: Option<&str>,
) -> (Shell, Arc<Conversation>, Box<dyn std::any::Any>) {
    let folder = machine.home.join("phone").to_string_lossy().into_owned();
    let setup = CoreSetup {
        folder,
        phone: "Riley's iPhone".into(),
        system: "iOS 27.2".into(),
        version: "0.1.0 (1)".into(),
    };
    let keys = Arc::new(Keychain::default());
    let core = Core::new(setup, keys.clone()).expect("a core");
    let phone = Arc::new(Phone::default());
    let watch = core.watch_machines(phone.clone());
    core.active(true);
    let (_socket, code) = machine.show_code();
    let id = core.pair(code.link(), phone.clone()).await.expect("paired");
    let card = || phone.cards.lock().unwrap().first().cloned();
    wait("the machine", || card().filter(|c| c.link == MachineLink::Connected)).await;
    let work = machine.home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let folder = Some(work.to_string_lossy().into_owned());
    let app = app.map(str::to_owned);
    let session = core.start(id.clone(), app, folder, false).await.expect("started");
    machine.sessions.push(session.clone());
    let talk = core.watch_conversation(id.clone(), session.clone(), phone.clone());
    let name = kr_hold::user().expect("an account").shell;
    let name = name.file_name().unwrap().to_string_lossy().into_owned();
    let shell = Shell { core, keys, phone, machine: id, session, name };
    let knows = |now: &Session| !now.commands.is_empty();
    wait("the shell", || {
        shell.phone.session.lock().unwrap().as_ref().filter(|s| knows(s)).map(drop)
    })
    .await;
    (shell, talk, Box::new(watch))
}

/// Draws its page once, before `kr` has seen what is in front, as Midnight Commander does. What the
/// shell showed before still waits to be sent then.
const PAGE: &str = r#"printf '\r'
sleep 0.0$1
printf '\033[?1049h\033[Honly page %s' "$1"
sleep 2
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_shell_without_marks_shows_its_screen() {
    let mut machine = Machine::start();
    // Start files without our lines. An empty one keeps zsh from asking to write one.
    std::fs::create_dir_all(machine.home.join(".config/fish")).unwrap();
    for file in [".zshrc", ".bashrc", ".bash_profile", ".config/fish/config.fish"] {
        std::fs::write(machine.home.join(file), "").unwrap();
    }
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.kind(SessionKind::Screen).await;
    shell.say("echo un\"\"marked", Vec::new());
    shell.shows("unmarked").await;
    assert!(shell.items().is_empty(), "{:?}", shell.items());
    // Once a shell with our lines would have said something, the screen says why this one doesn't.
    wait("the note", || {
        let screen = shell.phone.screen.lock().unwrap().clone()?;
        let says = screen.status.starts_with("This shell shows only in Terminal.");
        (says && screen.status.contains("setup at the computer")).then_some(())
    })
    .await;
    // A program that draws its page once. What the shell still had to send came after it, and stayed.
    std::fs::write(machine.home.join("work/page"), PAGE).unwrap();
    for number in 1..6 {
        let line = format!(r"bash -c 'exec -a mc sh ./page {number}'; printf '\033[?1049l'");
        shell.say(&line, Vec::new());
        shell.shows(&format!("only page {number}")).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let screen = shell.screen();
        assert!(screen.contains(&format!("only page {number}")), "page {number}: {screen}");
        wait("the page to go", || (!shell.screen().contains("only page")).then_some(())).await;
        // A person takes a moment too, and the first output after one makes `kr` look what is in front.
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    // An app that says nothing about a refused message still shows why on the screen.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    std::fs::write(machine.home.join("note"), "x\n").unwrap();
    let file = shell.upload(&machine.home.join("note"), "note.txt").await;
    shell.say("what is this", vec![file]);
    // What the shell says goes there again when the screen is drawn next, which may be at once.
    wait("the reason on the screen", || {
        let under = shell.phone.under.lock().unwrap();
        let says = under.iter().any(|said| said.starts_with("Put the file's name in [brackets]"));
        says.then_some(())
    })
    .await;
}

/// Says where it serves, then prints more than is kept, and then nothing more.
const SERVED: &str = r#"
import http.server, socketserver, sys, threading, time
at = ("127.0.0.1", int(sys.argv[1]))
server = socketserver.TCPServer(at, http.server.SimpleHTTPRequestHandler)
time.sleep(2)
threading.Thread(target=server.serve_forever).start()
print("http://127.0.0.1:%d/" % at[1])
time.sleep(3)
for number in range(100000):
    print("request", number)
open("said", "w").close()
"#;

#[tokio::test(flavor = "multi_thread")]
async fn a_command_that_no_phone_watched_is_whole_when_one_comes() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    let port = port::free();
    std::fs::write(work.join("served.py"), SERVED).unwrap();
    let line = format!("python3 -u served.py {port}");
    shell.say(&line, Vec::new());
    wait("the command", || {
        let ran = |item: &Item| matches!(&item.what, What::Ran { title, .. } if *title == line);
        shell.items().iter().any(ran).then_some(())
    })
    .await;

    // The phone leaves the session before the command prints, and is gone well after it has.
    drop(talk);
    wait("all of it printed", || work.join("said").exists().then_some(())).await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    let back = Arc::new(Phone::default());
    let (name, session) = (shell.machine.clone(), shell.session.clone());
    let _back = shell.core.watch_conversation(name, session, back.clone());
    wait("the newest line and the link", || {
        let items: Vec<Item> = back.items.lock().unwrap().values().cloned().collect();
        let newest = items.iter().any(|item| match &item.what {
            What::Ran { output, .. } => plain(output).contains("request 99999"),
            _ => false,
        });
        let link = items
            .iter()
            .any(|item| matches!(item.what, What::Link { port: at, up: true, .. } if at == port));
        (newest && link).then_some(())
    })
    .await;
}

/// An older version of the shell may not know what our lines ask of it, and would say so to the person.
#[tokio::test(flavor = "multi_thread")]
async fn our_lines_in_the_start_file_say_nothing() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let _terminal = shell.terminal();
    shell.run("echo fi''rst").await;
    let drawn = || String::from_utf8_lossy(&shell.phone.drawn.lock().unwrap()).into_owned();
    wait("the terminal", || drawn().contains("first").then_some(())).await;
    assert!(!drawn().contains("marks."), "{}", drawn());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_follows_a_real_shell() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    // Buttons for what is installed: every machine that runs this has nano.
    shell.offers("start/nano").await;
    let name = shell.name.clone();
    assert!(shell.items().is_empty(), "{:?}", shell.items());

    // A command is one item, with its output, exit status and time.
    let done = shell.run("echo hello-\"from\"-kr").await;
    assert_eq!(
        (done.state, done.output.trim(), done.exit),
        (RunState::Good, "hello-from-kr", Some(0))
    );
    let done = shell.run("sh -c 'exit 3'").await;
    assert_eq!((done.state, done.exit), (RunState::Failed, Some(3)));
    // At the prompt again it is told apart by that command, unless the person kept it to
    // themselves or it holds a secret.
    let ran = |want: &'static str| {
        let shell = &shell;
        wait(want, move || {
            let now = shell.now();
            (now.state == SessionState::Idle && now.detail == want).then_some(())
        })
    };
    ran("sh -c 'exit 3'").await;
    shell.say(" echo kept-to-myself", Vec::new());
    shell.done("echo kept-to-myself").await;
    shell.back().await;
    ran("").await;
    shell.run("echo shown").await;
    ran("echo shown").await;
    shell.run("true API_KEY=abc").await;
    ran("").await;

    // What a full-screen program draws is not what the command printed, also when it draws so much
    // that where it began is no longer kept.
    let line = r"printf '\033[?1049h'; seq 1 200000; printf '\033[?1049l'; echo after";
    let done = shell.run(line).await;
    assert_eq!(done.output.trim(), "after");
    assert_eq!(talk.output(done.id).await.expect("all of it").trim(), "after");
    // Nor is anything lost when a command starts on that screen, left there by the one before it.
    shell.run(r"printf '\033[?1049h'").await;
    let done = shell.run(r"printf '\033[?1049hdrawn\033[?1049l'; echo left").await;
    assert_eq!(done.output.trim(), "left");

    // Each part of this line is a new program in front. Stop ends the line, also with what the
    // phone saw a program ago. zsh drops a Ctrl-C that comes just as one program follows another,
    // so they change well away from 2.7 seconds, when the second one is seen and stopped.
    let line = "sleep 2; sleep 4; sleep 1";
    shell.start_program(line).await;
    let seen = shell.now().front;
    wait("another program", || (shell.now().front > seen).then_some(())).await;
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    shell.core.press(machine_id, session, seen, vec!["ctrl+c".into()]);
    assert_eq!(shell.done(line).await.state, RunState::Stopped);
    shell.back().await;

    // The shell is followed into a folder while what it started there still runs.
    let line = "mkdir deeper && cd deeper && sleep 5";
    shell.start_program(line).await;
    // The folder may be heard a moment before the state.
    wait("working in the folder", || {
        let now = shell.now();
        let working = matches!(now.state, SessionState::Working { .. });
        (working && now.folder.ends_with("/work/deeper")).then_some(())
    })
    .await;
    shell.done(line).await;
    shell.back().await;
    shell.run("cd ..").await;

    // What a person stops with Ctrl-C was not a failure.
    shell.start_program("sleep 30").await;
    shell.press("ctrl+c");
    shell.back().await;
    assert!(!shell.now().line.contains("failed"), "{:?}", shell.now());

    // A pager that leaves the screen as it is waits for the person all the same.
    shell.start_program("seq 100 | LESS=FRX less").await;
    shell.kind(SessionKind::Screen).await;
    // Leaving it is the first button.
    shell.offers("screen/quit").await;
    assert_eq!(shell.now().commands[0].id, "screen/quit", "{:?}", shell.now().commands);
    // It does nothing with Ctrl-C there.
    let stops = || shell.now().commands.iter().any(|command| command.id == "screen/stop");
    wait("no Stop", || (!stops()).then_some(())).await;
    shell.button("screen/quit", None).await;
    shell.back().await;
    // But only that ends its wait for more lines.
    std::fs::write(work.join("grows"), "one\ntwo\n").unwrap();
    shell.start_program("less +F grows").await;
    shell.offers("screen/stop").await;
    shell.button("screen/stop", None).await;
    wait("no Stop", || (!stops()).then_some(())).await;
    shell.button("screen/quit", None).await;
    shell.back().await;

    // A row that goes on in the next says so, and a word that ends the pager counts as sent.
    let address = format!("http://localhost:1234/{}end", "a".repeat(200));
    std::fs::write(work.join("far"), format!("{address}\n")).unwrap();
    shell.start_program("less far").await;
    let screen = shell.shows("end").await;
    let joined: String =
        screen.rows.iter().enumerate().fold(String::new(), |mut all, (row, text)| {
            all.push_str(&plain(text));
            if !screen.wraps.contains(&(row as u32)) {
                all.push('\n');
            }
            all
        });
    assert!(joined.contains(&address), "{screen:?}");
    assert!(!screen.edits, "a tap opens the address");
    shell.say("q", Vec::new());
    shell.back().await;

    // Progress bars end as their last line.
    let done = shell.run("printf '10%%\\r50%%\\r100%%\\n'").await;
    assert_eq!(done.output.trim(), "100%");

    // Output without a last new line has nothing of the shell's behind it.
    let done = shell.run("printf 'no new line'").await;
    assert_eq!(done.output.trim_end(), "no new line");

    // Also of one line that is longer than what an item holds.
    let done = shell.run("head -c 100000 /dev/zero | tr '\\0' x").await;
    assert!(done.more && done.output.trim_end().ends_with("xxx"), "{done:?}");

    // An agent's command says what it printed when it ends at once.
    let agent = work.join("claude");
    std::fs::write(&agent, "#!/bin/sh\necho 'Not logged in. Run /login.' >&2\nexit 1\n").unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&agent, mode).unwrap();
    let done = shell.run("./claude").await;
    assert_eq!((done.state, done.exit), (RunState::Failed, Some(1)));
    assert!(done.output.contains("Not logged in"), "{done:?}");

    // The person's aliases have buttons, and one that they use goes next to the Start buttons.
    shell.offers("alias/greet").await;
    let greet = shell.now().commands.into_iter().find(|c| c.id == "alias/greet").unwrap();
    assert_eq!((greet.name.as_str(), greet.hint.as_str()), ("greet", "echo hello from an alias"));
    assert!(greet.used >= 3 && greet.start, "{greet:?}");
    shell.button("alias/greet", None).await;
    let done = shell.done("greet").await;
    assert_eq!(done.output.trim(), "hello from an alias");

    // A shell of another kind started inside has its own aliases, and they don't follow out of it.
    let runs = |name: &&str| {
        let tried = std::process::Command::new(name).args(["-c", "true"]).status();
        *name != shell.name && tried.is_ok_and(|status| status.success())
    };
    if let Some(other) = ["bash", "zsh", "fish"].into_iter().find(runs) {
        shell.back().await;
        let knows = |of: &str| {
            let id = format!("alias/only_{of}");
            shell.now().commands.iter().any(|command| command.id == id)
        };
        shell.start_program(other).await;
        shell.offers(&format!("alias/only_{other}")).await;
        assert!(!knows(&shell.name), "{:?}", shell.now().commands);
        shell.say("exit", Vec::new());
        shell.done(other).await;
        shell.back().await;
        shell.offers(&format!("alias/only_{}", shell.name)).await;
        assert!(!knows(other), "{:?}", shell.now().commands);
    }
    shell.back().await;
    // A shell of its own kind started inside, with other places for programs and another alias:
    // neither replaces what the session's own shell handed over.
    let places = || std::fs::read_to_string(machine.home.join(".kalareach/path")).unwrap();
    let before = places();
    shell.start_program(&format!("env NESTED=1 {}", shell.name)).await;
    let done = shell.run_inside("echo inside").await;
    assert_eq!(done.output.trim(), "inside");
    shell.say("exit", Vec::new());
    shell.done(&format!("env NESTED=1 {}", shell.name)).await;
    shell.back().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(places(), before);
    let offered = shell.phone.cards.lock().unwrap()[0].apps.clone();
    assert!(!offered.iter().any(|app| app.id == "alias/only_nested"), "{offered:?}");
    assert!(!shell.now().commands.iter().any(|c| c.id == "alias/only_nested"));
    // A tap on a folder goes to it, also one whose name would run commands if it were read wrongly.
    let named = work.join("a'b \"c\" \\';touch p1;' $(touch p2) ; touch p3 `touch p4`\nd");
    std::fs::create_dir(&named).unwrap();
    shell.button("shell/folder", Some(named.to_str().unwrap())).await;
    shell.run("pwd > at").await;
    let at = std::fs::read_to_string(named.join("at")).unwrap();
    assert_eq!(at.trim_end(), named.to_str().unwrap());
    assert!((1..5).all(|n| !work.join(format!("p{n}")).exists()));
    assert_eq!(std::fs::read_dir(&named).unwrap().count(), 1);
    // A line of its own each time, so that an earlier one's item isn't taken for it. The folder
    // changes on the phone before the command is over, and until then nothing else can be tapped.
    shell.run("cd ./..").await;
    wait("out of it", || shell.now().folder.ends_with("/work").then_some(())).await;
    // Without a locale, as here, bash takes some bytes of a name outside ASCII for keys.
    let named = work.join("\u{a3}true; touch p5 #");
    std::fs::create_dir(&named).unwrap();
    shell.button("shell/folder", Some(named.to_str().unwrap())).await;
    shell.run("pwd > there").await;
    let at = std::fs::read_to_string(named.join("there")).unwrap();
    assert_eq!(at.trim_end(), named.to_str().unwrap());
    assert!(!work.join("p5").exists());
    shell.run("cd ../.").await;
    wait("out of it", || (!shell.now().folder.ends_with("#")).then_some(())).await;
    // The list for a new session has it too, and starts it at the first prompt.
    let offered =
        || shell.phone.cards.lock().unwrap()[0].apps.iter().any(|a| a.id == "alias/greet");
    wait("the alias in the list", || offered().then_some(())).await;
    // The phone keeps the button, and never what it stands for.
    let kept = wait("the list on the phone's disk", || {
        let kept = std::fs::read_to_string(machine.home.join("phone/machines.json")).ok()?;
        kept.contains("alias/greet").then_some(kept)
    })
    .await;
    assert!(!kept.contains("echo hello from an alias"), "an alias is on disk");
    let folder = Some(work.to_string_lossy().into_owned());
    let app = Some("alias/greet".to_owned());
    let second =
        shell.core.start(shell.machine.clone(), app, folder, false).await.expect("started");
    machine.sessions.push(second.clone());
    let other = Arc::new(Phone::default());
    let _second = shell.core.watch_conversation(shell.machine.clone(), second, other.clone());
    wait("the greeting", || {
        let items: Vec<Item> = other.items.lock().unwrap().values().cloned().collect();
        items.into_iter().find_map(|item| match item.what {
            What::Ran { title, state: RunState::Good, .. } => (title == "greet").then_some(()),
            _ => None,
        })
    })
    .await;

    // Long output keeps the end, and all of it can be asked for.
    let done = shell.run("seq 1 3000").await;
    assert!(done.more && done.output.trim_end().ends_with("\n3000"), "{done:?}");
    let all = talk.output(done.id).await.expect("all of it");
    assert!(plain(&all).starts_with("1\n2\n3\n"), "{}", &all[..40]);

    // A program that asks for the ground colour is told what the phone draws: dark until it says.
    std::fs::write(work.join("ground.py"), GROUND).unwrap();
    let asked = shell.run("python3 ground.py").await;
    assert_eq!(asked.output.trim(), "rgb:0505/0d0d/1111");
    shell.core.appearance(false);
    // Another line, so that the first run's item isn't taken for this one.
    let asked = shell.run("python3 ground.py light").await;
    assert_eq!(asked.output.trim(), "rgb:fdfd/fdfd/fcfc");

    // What is written while a command runs goes to it. A password is never kept.
    let line = "sh -c 'printf \"Name? \"; read name; echo \"got $name\"'";
    shell.start_program(line).await;
    shell.offers("shell/enter").await;
    shell.say("Bob", Vec::new());
    let done = shell.done(line).await;
    shell.back().await;
    assert!(done.output.contains("Name? Bob") && done.output.contains("got Bob"), "{done:?}");
    // A password question: the session waits for the person, and what a phone types for it goes to
    // the program. The next question has a number of its own.
    let line = "sh -c 'stty -echo; printf \"Password: \"; read a; echo; printf \"Again: \"; \
                read b; stty echo; echo; echo ${#a}-${#b}'";
    shell.start_program(line).await;
    let first = shell.asks(line).await;
    // Enter, y and n would be words for the password, so they are not offered.
    let offered: Vec<String> = shell.now().commands.into_iter().map(|command| command.id).collect();
    assert_eq!(offered, ["shell/stop"]);
    shell.password(first, "sekret-9").await.expect("typed");
    let second =
        wait("the next question", || shell.now().password.filter(|asked| *asked != first)).await;
    // An app from before the password line sends it as a message: it goes nowhere, and the phone
    // does not keep it.
    shell.say("sekret-as-a-message", Vec::new());
    wait("the note", || {
        let noted = shell.items().into_iter().any(|item| {
            matches!(item.what, What::Note { text, .. } if text.starts_with("Not sent: a password"))
        });
        noted.then_some(())
    })
    .await;
    let late = shell.password(first, "sekret-late").await.unwrap_err();
    assert!(late.to_string().starts_with("Nothing was sent"), "{late}");
    shell.password(second, "sekret").await.expect("typed");
    let done = shell.done(line).await;
    shell.back().await;
    assert!(done.output.contains("Password:") && done.output.contains("8-6"), "{done:?}");
    let sent =
        |item: &Item| matches!(&item.what, What::Note { text, .. } if text == "Password sent");
    wait("the notes", || {
        (shell.items().iter().filter(|item| sent(item)).count() == 2).then_some(())
    })
    .await;
    wait("no question", || shell.now().password.is_none().then_some(())).await;

    // Answered at the desk, the question is gone, and what was meant for it is thrown away: `cat`
    // would show it.
    let line =
        "sh -c 'stty -echo; printf \"Code: \"; read a; stty echo; echo; echo got ${#a}; cat'";
    shell.start_program(line).await;
    let asked = shell.asks(line).await;
    shell.press("x");
    shell.press("enter");
    wait("the question to go", || {
        let now = shell.now();
        let working = matches!(now.state, SessionState::Working { .. });
        (now.password.is_none() && working).then_some(())
    })
    .await;
    let late = shell.password(asked, "sekret-late").await.unwrap_err();
    assert!(late.to_string().starts_with("Nothing was sent"), "{late}");
    shell.press("ctrl+d");
    let done = shell.done(line).await;
    shell.back().await;
    assert!(done.output.contains("got 1") && !done.output.contains("sekret"), "{done:?}");

    // Stop is what a password question still offers, and it stops the program that asks.
    let line = "python3 -c 'import getpass; getpass.getpass(\"Code: \")'";
    shell.start_program(line).await;
    shell.asks(line).await;
    shell.button("shell/stop", None).await;
    let done = shell.done(line).await;
    shell.back().await;
    assert_eq!(done.state, RunState::Stopped, "{done:?}");
    wait("no question", || shell.now().password.is_none().then_some(())).await;

    // With a star for each letter, as `sudo` does on some systems.
    std::fs::write(work.join("sudo"), STARS).unwrap();
    let line = "python3 ./sudo";
    shell.start_program(line).await;
    let asked = shell.asks(line).await;
    shell.password(asked, "sekret").await.expect("typed");
    let done = shell.done(line).await;
    shell.back().await;
    assert!(done.output.contains("got 6"), "{done:?}");
    // What `sudo` runs for the person has the terminal the same way, and asks for no password.
    let line = "python3 ./sudo child";
    shell.start_program(line).await;
    wait("its question", || {
        let asked = shell.items().into_iter().any(|item| {
            matches!(item.what, What::Ran { title, output, .. }
                if title == line && plain(&output).contains("[sudo] password:"))
        });
        asked.then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(shell.now().password, None);
    shell.press("enter");
    shell.done(line).await;
    shell.back().await;
    // Nor does a command in a terminal that was left not to show what is typed.
    let line = "sh -c 'stty -echo; echo left like that; sleep 4; stty echo'";
    shell.start_program(line).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(shell.now().password, None);
    shell.done(line).await;
    shell.back().await;

    // What was typed for a password is in no item and in no file, neither here nor on the phone.
    assert!(!format!("{:?}", shell.items()).contains("sekret"));
    assert_eq!(holding(&machine.home, b"sekret"), Vec::<PathBuf>::new());

    // A question with a menu is answered with the arrows. The buttons wait until the program has
    // drawn it, as a person would.
    std::fs::write(work.join("menu.py"), MENU).unwrap();
    shell.start_program("python3 menu.py").await;
    shell.offers("shell/down").await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    for key in ["shell/down", "shell/down", "shell/up", "shell/enter"] {
        shell.button(key, None).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let done = shell.done("python3 menu.py").await;
    shell.back().await;
    assert!(done.output.contains("picked two"), "{done:?}");

    // A half typed line at the desk is put aside for what comes from the phone.
    let size = TermSize { cols: 80, rows: 24 };
    let terminal = shell.core.terminal(
        shell.machine.clone(),
        shell.session.clone(),
        size,
        shell.phone.clone(),
    );
    terminal.type_in(b"echo half-a-li".to_vec());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let done = shell.run("echo whole").await;
    assert_eq!(done.output.trim(), "whole");
    // And it comes back, a moment after the command has ended.
    shell.stands_again("half-a-li", "whole").await;
    terminal.type_in(b"ne\r".to_vec());
    assert_eq!(shell.done("echo half-a-line").await.output.trim(), "half-a-line");

    // Empty lines and a clock in the prompt add nothing.
    let count = shell.items().len();
    let clock = match name.as_str() {
        "zsh" => "TMOUT=1; TRAPALRM() { zle && zle reset-prompt }; PROMPT='%* $ '; RPROMPT='%*'",
        "fish" => {
            "function fish_prompt; date '+%T > '; end; sh -c \"while sleep 1; do kill -WINCH $fish_pid; done\" &"
        }
        _ => "( while sleep 1; do printf '\\r%s $ ' \"$(date +%T)\"; done ) &",
    };
    shell.run(clock).await;
    terminal.type_in(b"\r\r\r".to_vec());
    let seconds = std::env::var("KR_CLOCK_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
    for second in 1..=seconds {
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(shell.items().len(), count + 1, "after {second} s: {:?}", shell.items());
    }
    println!("{seconds} s of a clock in the {name} prompt: {} items before and after", count + 1);
    assert_eq!(shell.now().kind, SessionKind::Shell);
    // The clock would go on writing over the programs below, and move their cursor.
    match name.as_str() {
        "zsh" => {}
        "fish" => drop(shell.run("kill $last_pid").await),
        _ => drop(shell.run("kill $!; wait").await),
    }

    // A web app gets a link while it listens.
    let port = port::free();
    // Not `python3 -m http.server`: it looks up the machine's own name before it listens, which
    // takes half a minute on some Macs.
    std::fs::write(work.join("web.py"), WEB).unwrap();
    let server = format!("python3 -u web.py {port}");
    shell.say(&server, Vec::new());
    let link = |up: bool| {
        shell.items().into_iter().any(|item| {
            matches!(item.what, What::Link { port: at, up: now, .. } if at == port && now == up)
        })
    };
    wait("the link", || link(true).then_some(())).await;
    shell.press("ctrl+c");
    wait("the link going", || link(false).then_some(())).await;
    shell.done(&server).await;
    shell.prompt().await;

    // ssh and its like read as open, also before they turn anything on: at a password prompt
    // nothing is working. A script that goes by one of those names waits in the same way.
    let prompt = "import sys\nprint('Password: ', end='', flush=True)\nsys.stdin.readline()\n";
    std::fs::write(work.join("telnet"), prompt).unwrap();
    let line = "python3 ./telnet";
    shell.start_program(line).await;
    wait("open, not working", || {
        let open = shell.items().iter().any(|item| {
            matches!(&item.what, What::Ran { title, state: RunState::Open, .. } if title == line)
        });
        (open && shell.now().state == SessionState::Idle).then_some(())
    })
    .await;
    // A message is no password.
    shell.press("enter");
    shell.done(line).await;
    shell.back().await;
    shell.prompt().await;

    // So does a plain shell in a container.
    std::fs::write(work.join("docker"), prompt).unwrap();
    let line = "python3 ./docker exec -it web sh";
    shell.start_program(line).await;
    shell.open(line).await;
    shell.press("enter");
    shell.done(line).await;
    shell.back().await;
    shell.prompt().await;

    // At the password of a program that shows its screen, its own buttons stay. Its Stop stops it,
    // and a phone that sends the password as a message reads on the screen where it went.
    std::fs::write(work.join("ssh"), REMOTE).unwrap();
    let line = "python3 ./ssh";
    shell.start_program(line).await;
    wait("its question", || shell.now().password).await;
    shell.button("screen/stop", None).await;
    shell.back().await;
    shell.prompt().await;
    shell.start_program(line).await;
    let asked = wait("its question", || shell.now().password).await;
    shell.kind(SessionKind::Screen).await;
    shell.say("sekret-as-a-message", Vec::new());
    wait("where it went", || {
        let screen = shell.phone.screen.lock().unwrap().clone()?;
        (screen.status == "Not sent: a password is asked for here. Type it in Terminal.")
            .then_some(())
    })
    .await;
    shell.password(asked, "sekret").await.expect("typed");
    shell.shows("remote$").await;
    wait("its buttons", || {
        let ids: Vec<String> = shell.now().commands.into_iter().map(|command| command.id).collect();
        let own = ids.iter().any(|id| id == "screen/escape");
        (own && !ids.iter().any(|id| id.starts_with("shell/"))).then_some(())
    })
    .await;
    shell.say("exit", Vec::new());
    shell.back().await;
    shell.prompt().await;

    // A REPL shows its screen.
    shell.start_program("python3 -q").await;
    shell.kind(SessionKind::Screen).await;
    shell.shows(">>>").await;
    shell.open("python3 -q").await;
    shell.say("6*7", Vec::new());
    shell.shows("42").await;
    // A pull has nothing to scroll here, and brings no old line back.
    let front = shell.now().front;
    shell.core.scroll(shell.machine.clone(), shell.session.clone(), front, -3);
    tokio::time::sleep(Duration::from_millis(500)).await;
    shell.say("100+1", Vec::new());
    shell.shows(">>> 100+1").await;
    shell.button("screen/quit", None).await;
    shell.done("python3 -q").await;
    shell.prompt().await;

    // nano: its text without its own rows, and buttons for its keys.
    std::fs::write(work.join("notes.txt"), "first line\nsecond line\n").unwrap();
    shell.say("nano notes.txt", Vec::new());
    shell.kind(SessionKind::Screen).await;
    let screen = shell.shows("second line").await;
    assert_eq!(screen.title, "notes.txt");
    shell.open("nano notes.txt").await;
    let rows: Vec<String> = screen.rows.iter().map(|row| plain(row)).collect();
    assert_eq!(rows, ["first line", "second line"], "no title and key rows");
    shell.offers("nano/save").await;
    // Where the cursor is: nano says it in its own row, which the phone gets as the status.
    shell.button("nano/position", None).await;
    wait("the position", || {
        let screen = shell.phone.screen.lock().unwrap().clone()?;
        screen.status.starts_with("line ").then_some(())
    })
    .await;
    // Tap after "second" and type there, with a line break.
    let front = shell.now().front;
    shell.core.move_cursor(shell.machine.clone(), shell.session.clone(), front, 1, 6);
    wait("the cursor", || {
        let screen = shell.phone.screen.lock().unwrap().clone()?;
        screen.cursor.filter(|c| (c.row, c.col) == (1, 6))
    })
    .await;
    shell.say(",\nthird and", Vec::new());
    shell.shows("third and line").await;
    shell.button("nano/save", None).await;
    shell.shows("third and").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    shell.button("nano/exit", None).await;
    shell.done("nano notes.txt").await;
    shell.prompt().await;
    let done = shell.run("cat notes.txt").await;
    assert_eq!(done.output.trim_end(), "first line\nsecond,\nthird and line");

    // A tap lands where it was also behind a tab, which the screen shows as eight spaces. pico, which
    // macOS calls nano, has no way to be told a column.
    if cfg!(target_os = "linux") {
        std::fs::write(work.join("tabs.txt"), "\tone two\n").unwrap();
        shell.say("nano tabs.txt", Vec::new());
        shell.shows("one two").await;
        let front = shell.now().front;
        shell.core.move_cursor(shell.machine.clone(), shell.session.clone(), front, 0, 12);
        wait("the cursor", || {
            let screen = shell.phone.screen.lock().unwrap().clone()?;
            screen.cursor.filter(|c| (c.row, c.col) == (0, 12))
        })
        .await;
        shell.say("and ", Vec::new());
        shell.shows("one and two").await;
        shell.button("nano/save", None).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        shell.button("nano/exit", None).await;
        shell.done("nano tabs.txt").await;
        shell.prompt().await;
        let done = shell.run("cat tabs.txt").await;
        assert!(done.output.trim_end().ends_with("one and two"), "{done:?}");
    }

    // vim saves by a button too, also while it takes text.
    shell.say("vim -u NONE -i NONE draft.txt", Vec::new());
    shell.kind(SessionKind::Screen).await;
    shell.offers("vim/save").await;
    // Its buttons can be there before it has drawn anything.
    wait("vim's own screen, where a tap places the cursor", || {
        shell.phone.screen.lock().unwrap().as_ref()?.edits.then_some(())
    })
    .await;
    shell.say("i", Vec::new());
    shell.say("from the phone", Vec::new());
    shell.shows("from the phone").await;
    shell.button("vim/save", None).await;
    shell.shows("written").await;
    shell.button("vim/save-quit", None).await;
    shell.done("vim -u NONE -i NONE draft.txt").await;
    shell.prompt().await;
    let done = shell.run("cat draft.txt").await;
    assert_eq!(done.output.trim_end(), "from the phone");

    // A tap in another line of vim puts the cursor there: past a line that is wrapped, into its
    // third row, over wide letters, behind tabs, and near the bottom, where vim moves the text. The
    // file is longer than the screen, and has been scrolled. While vim takes text and while not.
    let long: String = (1..60).map(|n| format!("w{n} ")).collect();
    let more: String = (1..60).map(|n| format!("more {n} here\n")).collect();
    let lines = format!("first\n{long}\nthird line\n日本語 one two\n\ta\tone two\nlast\n{more}");
    // The end of the file is a wrapped line, or every line nearly fills its row.
    let full: String = (1..20).map(|n| format!("line {n} {}\n", "x".repeat(60))).collect();
    std::fs::write(work.join("one.txt"), &long).unwrap();
    std::fs::write(work.join("full.txt"), &full).unwrap();
    for (mouse, file) in [("", "tap.txt"), ("-c 'set mouse=a ttymouse=sgr' ", "mouse.txt")] {
        std::fs::write(work.join(file), &lines).unwrap();
        let line = format!("vim -u NONE -i NONE -c 'set nocp so=5' {mouse}{file}");
        shell.say(&line, Vec::new());
        shell.kind(SessionKind::Screen).await;
        shell.offers("vim/save").await;
        shell.shows("last").await;
        shell.say("G", Vec::new());
        shell.shows("more 59 here").await;
        shell.say("gg", Vec::new());
        shell.shows("first").await;
        tap(&shell, "third line", 6).await;
        tap(&shell, "w59", 3).await;
        tap(&shell, "w30", 3).await;
        tap(&shell, "more 14 here", 5).await;
        tap(&shell, "日本語", 7).await;
        shell.button("vim/write", None).await;
        shell.shows("INSERT").await;
        shell.say("in ", Vec::new());
        shell.shows("in one").await;
        tap(&shell, "        a       one", 20).await;
        shell.say("and ", Vec::new());
        shell.shows("one and two").await;
        tap(&shell, "first", 5).await;
        shell.say(" word", Vec::new());
        shell.shows("first word").await;
        shell.button("vim/save-quit", None).await;
        shell.done(&line).await;
        shell.prompt().await;
        let wrote = std::fs::read_to_string(work.join(file)).unwrap();
        let want = lines
            .replace("first", "first word")
            .replace("日本語 one", "日本語 in one")
            .replace("\tone two", "\tone and two");
        assert_eq!(wrote, want, "{file}");
    }
    for (file, text) in [("one.txt", "w59"), ("full.txt", "line 19")] {
        let line = format!("vim -u NONE -i NONE -c 'set nocp' {file}");
        shell.say(&line, Vec::new());
        shell.kind(SessionKind::Screen).await;
        shell.offers("vim/save").await;
        tap(&shell, text, 3).await;
        shell.button("vim/save-quit", None).await;
        shell.done(&line).await;
        shell.prompt().await;
    }

    // A picture that a program links to stands in the conversation.
    std::fs::write(work.join("chart.png"), "png").unwrap();
    shell.run(r#"printf '\033]8;;file://%s\007chart\033]8;;\007\n' "$PWD/chart.png""#).await;
    wait("the picture", || {
        let linked = shell.items().into_iter().any(|item| {
            matches!(item.what, What::File { file } if file.name == "chart.png" && file.size == 3)
        });
        linked.then_some(())
    })
    .await;

    // An attached file stands in brackets and arrives as its path.
    let photo = machine.home.join("photo.txt");
    std::fs::write(&photo, "from the phone\n").unwrap();
    let file = shell
        .core
        .upload(
            shell.machine.clone(),
            shell.session.clone(),
            photo.to_string_lossy().into_owned(),
            "photo.txt".into(),
            shell.phone.clone(),
        )
        .await
        .expect("uploaded");
    let uploaded = file.file.path.clone();
    shell.say("cat [photo.txt] '[other]'", vec![file]);
    let done = wait("the file", || {
        shell.items().into_iter().find_map(|item| match item.what {
            What::Ran { title, output, state, .. }
                if title.starts_with("cat '") && state != RunState::Running =>
            {
                Some((title, plain(&output)))
            }
            _ => None,
        })
    })
    .await;
    assert_eq!(done.0, format!("cat '{uploaded}' '[other]'"));
    assert!(done.1.contains("from the phone"), "{done:?}");
    let _ = std::fs::remove_file(&uploaded);
    // Its name says nothing to the shell, also between quotes of the person's own.
    let file = shell.upload(&photo, "a$(touch ran)`touch ran`!b.txt").await;
    let uploaded = file.file.path.clone();
    shell.say(&format!("echo \"[{}]\"", file.file.name), vec![file]);
    let echoed = || {
        shell.items().into_iter().find_map(|item| match item.what {
            What::Ran { output, state: RunState::Good, .. } => {
                plain(&output).contains(&uploaded).then_some(())
            }
            _ => None,
        })
    };
    wait("its path", echoed).await;
    assert!(!work.join("ran").exists(), "the name ran something");
    let _ = std::fs::remove_file(&uploaded);

    // A program that a plugin file calls an agent is given the path of a file that the text
    // doesn't name, and takes it as it is shown as its screen.
    let plugins = machine.home.join(".kalareach/plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let plugin = "version = 2\nname = 'Echo'\n[program]\ncommands = ['echoagent']\nagent = true\n\
                  [screen]\nstop = 'ctrl+d'\n";
    std::fs::write(plugins.join("echoagent.toml"), plugin).unwrap();
    let echo = work.join("echoagent");
    std::fs::write(&echo, ECHO).unwrap();
    std::fs::set_permissions(&echo, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    // The plugin files are looked at again when a command ends.
    shell.run("true").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    shell.start_program("./echoagent").await;
    shell.kind(SessionKind::Screen).await;
    shell.shows("echo agent ready").await;
    wait("files", || shell.now().takes_files.then_some(())).await;
    let file = shell
        .core
        .upload(
            shell.machine.clone(),
            shell.session.clone(),
            photo.to_string_lossy().into_owned(),
            "photo.txt".into(),
            shell.phone.clone(),
        )
        .await
        .expect("uploaded");
    let uploaded = file.file.path.clone();
    shell.say("what is in this?", vec![file]);
    shell.shows("noted").await;
    let got = std::fs::read_to_string(work.join("got.txt")).unwrap();
    assert_eq!(got, format!("what is in this? {uploaded}\n"));
    // Nothing but its screen says that it asks, so that is looked at.
    shell.say("tidy up", Vec::new());
    let card = shell.carded("Delete the drafts? [y/N]").await;
    shell.tap(&card, "y").await;
    shell.shows("answered y").await;
    wait("no card", || shell.card().is_none().then_some(())).await;
    // Its plugin says how it is stopped. Ctrl+C would break it off.
    shell.button("screen/stop", None).await;
    shell.done("./echoagent").await;
    let got = std::fs::read_to_string(work.join("got.txt")).unwrap();
    assert!(got.ends_with("left by itself\n"), "{got}");
    shell.prompt().await;
    assert!(!shell.now().takes_files, "a shell would lose it");
    let _ = std::fs::remove_file(&uploaded);

    // An update restarts the main process. With no session left, the list for a new one still
    // has the aliases and starts them.
    for session in machine.sessions.clone() {
        let _ = shell.core.close(shell.machine.clone(), session).await;
    }
    wait("no session", || shell.phone.cards.lock().unwrap()[0].sessions.is_empty().then_some(()))
        .await;
    machine.restart_after(|_| {});
    let app = Some("alias/greet".to_owned());
    let started = async {
        loop {
            match shell.core.start(shell.machine.clone(), app.clone(), None, false).await {
                Ok(session) => return session,
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            }
        }
    };
    let third = tokio::time::timeout(Duration::from_secs(20), started).await.expect("started");
    machine.sessions.push(third);
}

/// A tmux server of a test's own, ended with the test. It is found by the path of its socket.
struct Tmux(String);

impl Tmux {
    /// What it says of the window in front, in tmux's format.
    fn says(&self, format: &str) -> String {
        let shows = ["-S", &self.0, "display-message", "-p", format];
        let out = std::process::Command::new("tmux").args(shows).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let _ = std::process::Command::new("tmux").args(["-S", &self.0, "kill-server"]).output();
    }
}

/// The next pane comes alone, at the full width of a phone's screen.
#[tokio::test(flavor = "multi_thread")]
async fn tmux_goes_to_the_next_pane_and_shows_it_alone() {
    if std::process::Command::new("tmux").arg("-V").output().is_err() {
        return;
    }
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let tmux = Tmux(machine.home.join("tmux").display().to_string());
    shell.start_program(&format!("tmux -S {} -f /dev/null new-session", tmux.0)).await;
    let window = || tmux.says("#{window_panes} #{pane_index} #{window_zoomed_flag}");
    let becomes = |wanted: &'static str| wait(wanted, move || (window() == wanted).then_some(()));
    shell.button("tmux/split", None).await;
    becomes("2 1 0").await;
    shell.button("tmux/zoom", None).await;
    becomes("2 1 1").await;
    shell.button("tmux/pane", None).await;
    becomes("2 0 1").await;
    shell.button("tmux/pane", None).await;
    becomes("2 1 1").await;
}

/// Many start tmux last in their start file, and no shell of ours comes to its prompt then. What was
/// sent before that waits for the person, because anything may run in a tmux from before.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_goes_to_the_tmux_of_the_start_file() {
    if std::process::Command::new("tmux").arg("-V").output().is_err() {
        return;
    }
    for exec in ["", "exec "] {
        let mut machine = Machine::start();
        start_files(&machine.home);
        let tmux = Tmux(machine.home.join("tmux").display().to_string());
        let starts = format!("{exec}tmux -S {} -f /dev/null new-session", tmux.0);
        let sh = format!("[ -n \"$TMUX\" ] || {{ touch ~/begun; sleep 1.2; {starts}; }}\n");
        let fish = format!("set -q TMUX; or begin; touch ~/begun; sleep 1.2; {starts}; end\n");
        for (file, starts) in
            [(".zshrc", &sh), (".bashrc", &sh), (".config/fish/config.fish", &fish)]
        {
            let file = machine.home.join(file);
            let ours = std::fs::read_to_string(&file).unwrap();
            std::fs::write(&file, starts.to_owned() + &ours).unwrap();
        }
        let (shell, _talk, _watch) = start(&mut machine).await;
        let begun = machine.home.join("begun");
        wait("the start file", || begun.exists().then_some(())).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let there = |name: &'static str| {
            let file = machine.home.join("work").join(name);
            wait(name, move || file.exists().then_some(()))
        };
        shell.say("touch first", Vec::new());
        let (first, ..) = wait("held", || shell.waits("touch first").filter(|row| row.2)).await;
        shell.say("touch second", Vec::new());
        there("second").await;
        assert!(!machine.home.join("work/first").exists());
        shell.row("held/send", &first).await;
        there("first").await;
        assert_ne!(tmux.says("#{window_panes}"), "", "it ran after tmux");
    }
}

/// The pico of this system, which a Mac calls nano. On Linux it comes with Alpine, or `KR_PICO` says
/// where it is.
fn pico() -> Option<PathBuf> {
    let usual = if cfg!(target_os = "macos") { "/usr/bin/pico" } else { "/usr/bin/pico.alpine" };
    let path = std::env::var_os("KR_PICO").map_or_else(|| PathBuf::from(usual), PathBuf::from);
    path.exists().then_some(path)
}

/// pico holds one file, so a second one starts it again, after saving the first when it has changes
/// and the person says so.
#[tokio::test(flavor = "multi_thread")]
async fn pico_is_started_again_for_a_second_file() {
    let Some(pico) = pico() else { return };
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    std::os::unix::fs::symlink(pico, work.join("nano")).unwrap();
    // The first one's name is no sign of changes, though nano writes "Modified" after such a name.
    for (name, holds) in
        [("lastModified", "first file\n"), ("b.txt", "second file\n"), ("c", "third\n")]
    {
        std::fs::write(work.join(name), holds).unwrap();
    }
    shell.run("export PATH=\"$PWD:$PATH\"").await;
    shell.start_program("nano lastModified").await;
    shell.shows("first file").await;
    shell.offers("nano/save").await;

    // Without changes it is left and started with the new file, where the words go.
    let second = shell.upload(&work.join("b.txt"), "b.txt").await;
    let second_at = second.file.path.clone();
    shell.say("[b.txt] typed", vec![second]);
    shell.shows("typedsecond file").await;
    shell.done("nano lastModified").await;

    // With changes it says so, and saves them only on the person's word.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    let third = shell.upload(&work.join("c"), "c.txt").await;
    shell.say("", vec![third.clone()]);
    let refusal = || shell.phone.refused.lock().unwrap().as_ref()?.first().cloned();
    let (said, why) = wait("the refusal", refusal).await;
    assert_eq!(why, "The open file has unsaved changes.");
    shell.offers("nano/save-open").await;
    // A message that the person deletes takes the offer with it.
    talk.cancel(said);
    let offered = || shell.now().commands.iter().any(|command| command.id == "nano/save-open");
    wait("the offer to go", || (!offered()).then_some(())).await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("", vec![third]);
    wait("the refusal again", refusal).await;
    shell.offers("nano/save-open").await;
    shell.button("nano/save-open", None).await;
    shell.shows("third").await;
    // It is in nano now, so it doesn't show as failed any more.
    wait("the refusal to go", || (*shell.phone.failed.lock().unwrap() == 0).then_some(())).await;
    *shell.phone.refused.lock().unwrap() = None;
    assert_eq!(std::fs::read_to_string(&second_at).unwrap(), "typedsecond file\n");
    shell.button("nano/exit", None).await;
    shell.prompt().await;

    // At the shell a file that the text doesn't name isn't dropped without a word.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    let unnamed = shell.upload(&work.join("c"), "d.txt").await;
    let third_at = unnamed.file.path.clone();
    shell.say("echo what is this", vec![unnamed]);
    let (_, why) = wait("the refusal of an unnamed file", refusal).await;
    assert_eq!(why, "Put the file's name in [brackets] in your text, where it goes.");
    // A save that fails loses neither the file nor the words: the message stays, with its button.
    let locked = work.join("locked");
    std::fs::write(&locked, "kept\n").unwrap();
    std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o444)).unwrap();
    shell.start_program("nano locked").await;
    shell.shows("kept").await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("x", Vec::new());
    shell.shows("xkept").await;
    let fourth = shell.upload(&work.join("c"), "e.txt").await;
    let fourth_at = fourth.file.path.clone();
    shell.say("", vec![fourth]);
    wait("the message waits", || (*shell.phone.failed.lock().unwrap() == 2).then_some(())).await;
    shell.offers("nano/save-open").await;
    let front = shell.now().front;
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let saved = shell.core.run(machine_id, session, front, "nano/save-open".to_owned(), None).await;
    assert!(saved.is_err(), "{saved:?}");
    assert_eq!(*shell.phone.failed.lock().unwrap(), 2, "the message went");
    shell.offers("nano/save-open").await;
    for file in [&second_at, &third_at, &fourth_at] {
        let _ = std::fs::remove_file(file);
    }
}

/// Runs these words in a terminal of its own, as `ssh` and `sudo` do.
const ELSEWHERE: &str = r#"
import os, pty
def there(*words):
    size = os.get_terminal_size()
    stty = f'stty rows {size.lines} cols {size.columns}; exec "$0" "$@"'
    pty.spawn(["sh", "-c", stty, *words])
"#;

/// Under crontab, sudo or ssh another program's process is in front, and only what nano draws says that
/// it is there. It has its text, its buttons and its files like anywhere, and what comes after it in
/// the same process is that program's again.
#[tokio::test(flavor = "multi_thread")]
async fn an_editor_inside_another_program_is_known_by_what_it_draws() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    std::fs::write(work.join("notes.txt"), "first line\nsecond line\n").unwrap();
    std::fs::write(work.join("more.txt"), "third line\n").unwrap();
    // It reads the keys itself, before and after, as a shell on another computer does.
    let there = "for wanted in ('Edit? ', 'Again? '):\n    \
            print('ran', input(wanted))\n    \
            there('nano', 'notes.txt')\n\
        print('ran', input('Leave? '))\n";
    std::fs::write(work.join("ssh"), ELSEWHERE.to_owned() + there).unwrap();
    shell.start_program("python3 ./ssh").await;
    for wanted in ["Edit?", "Again?"] {
        shell.shows(wanted).await;
        shell.say("yes", Vec::new());
        shell.offers("nano/save").await;
        // The whole screen of the other program may still stand there for a moment.
        let screen = || shell.phone.screen.lock().unwrap().clone();
        let text = |screen: ScreenText| (screen.title == "notes.txt").then_some(screen);
        let screen = wait("the text alone", || screen().and_then(text)).await;
        assert_eq!(screen.rows, ["first line", "second line"], "{wanted}");
        assert!(screen.edits);
        // On another computer it has no file of this one.
        let more = shell.upload(&work.join("more.txt"), "more.txt").await;
        let more_at = more.file.path.clone();
        let why = shell.refused(&talk, shell.now().front, "", vec![more]).await;
        assert_eq!(why, "This nano runs on another computer, without the file.");
        let _ = std::fs::remove_file(more_at);
        let editor = shell.now().front;
        shell.button("nano/exit", None).await;
        // Its buttons go with it.
        shell.offers("screen/enter").await;
        // Words for it that come late go nowhere: a shell on another computer would run them.
        wait("another in front", || (shell.now().front > editor).then_some(())).await;
        let why = shell.refused(&talk, editor, "late", Vec::new()).await;
        assert_eq!(why, "The program changed before this arrived, so nothing was done.");
    }
    shell.shows("Leave?").await;
    assert!(!shell.now().commands.iter().any(|command| command.id.starts_with("nano/")));
    shell.say("yes", Vec::new());
    let done = shell.done("python3 ./ssh").await;
    assert!(!done.output.contains("late"), "{}", done.output);
    shell.prompt().await;

    // One whose options say what it runs.
    let sudo = "import sys\nthere(*sys.argv[1:])\n";
    std::fs::write(work.join("sudo"), ELSEWHERE.to_owned() + sudo).unwrap();
    let line = "python3 ./sudo nano notes.txt";
    shell.start_program(line).await;
    shell.offers("nano/save").await;
    assert_eq!(shell.shows("second line").await.title, "notes.txt");
    shell.button("nano/exit", None).await;
    shell.done(line).await;
    shell.prompt().await;

    let commit = "git -c user.name=a -c user.email=a@b.c -c core.editor=nano commit --allow-empty";
    shell.run("git init -q .").await;
    shell.start_program(commit).await;
    let started = Instant::now();
    shell.offers("nano/save").await;
    shell.shows("# Please enter the commit message").await;
    // A second file opens beside the first one. pico, which macOS calls nano, can't do that.
    if cfg!(target_os = "linux") {
        let more = shell.upload(&work.join("more.txt"), "more.txt").await;
        let more_at = more.file.path.clone();
        shell.say("", vec![more]);
        shell.shows("third line").await;
        shell.button("nano/exit", None).await;
        shell.shows("# Please enter the commit message").await;
        let _ = std::fs::remove_file(more_at);
    }
    shell.say("from the phone", Vec::new());
    shell.shows("from the phone").await;
    shell.button("nano/save", None).await;
    // The name to save it under, which this nano asks for each time.
    wait("the file", || {
        let screen = shell.phone.screen.lock().unwrap().clone()?;
        screen.status.contains("Wrote").then_some(())
    })
    .await;
    // What an agent leaves on the shell's screen after this long isn't shown. This is git's.
    tokio::time::sleep(Duration::from_secs(6).saturating_sub(started.elapsed())).await;
    shell.button("nano/exit", None).await;
    let done = shell.done(commit).await;
    assert!(done.output.contains("from the phone"), "{}", done.output);
    shell.prompt().await;
    let done = shell.run("git log --format=%s").await;
    assert_eq!(done.output.trim(), "from the phone");
}

/// Draws a nano in its own process, and a shell in its place, as two windows of a tmux on another
/// computer do. Says in the end what it was sent.
const WINDOWS: &str = r#"
import os, termios, tty
before = termios.tcgetattr(0)
tty.setraw(0)
end = os.get_terminal_size().lines
draw = lambda text: os.write(1, b"\x1b[H\x1b[2J" + text.encode())
nano = "  GNU nano 8.7        notes.txt\r\nmilk" + \
    f"\x1b[{end - 1};1H^G Help   ^O Write Out\x1b[{end};1H^X Exit   ^R Read File\x1b[2;1H"
os.write(1, b"\x1b[?1049h")
draw(nano)
got = b""
while not got.endswith(b"q"):
    got += os.read(0, 1)
    if got.endswith(b"2"):
        draw("me@there:~$ ")
    elif got.endswith(b"1"):
        draw(nano)
termios.tcsetattr(0, termios.TCSADRAIN, before)
os.write(1, b"\x1b[?1049lgot " + got + b"\r\n")
"#;

/// The process in front stays the same, and with it nothing else than the picture says that words for
/// nano would now be a command.
#[tokio::test(flavor = "multi_thread")]
async fn a_shell_in_the_place_of_an_editor_gets_nothing_that_was_for_it() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    std::fs::write(machine.home.join("work/ssh"), WINDOWS).unwrap();
    let line = "python3 ./ssh";
    shell.start_program(line).await;
    for _ in 0..2 {
        shell.offers("nano/save").await;
        let editor = shell.now().front;
        shell.press("2");
        shell.offers("screen/enter").await;
        wait("another in front", || (shell.now().front > editor).then_some(())).await;
        let there = shell.now().front;
        let why = shell.refused(&talk, editor, "late", Vec::new()).await;
        assert_eq!(why, "The program changed before this arrived, so nothing was done.");
        shell.press("1");
        shell.offers("nano/save").await;
        wait("nano again", || (shell.now().front > there).then_some(())).await;
    }
    shell.press("q");
    let done = shell.done(line).await;
    assert!(done.output.contains("got 2121q"), "{}", done.output);
}

/// Its questions may be anywhere on the screen, and Enter could say yes to one.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_behind_another_program_gets_no_words() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let asks = r#"
there("sh", "-c", r'printf "\033[?1049hAllow this? Enter says yes. "; read a; echo "allowed <$a>"')
"#;
    let work = machine.home.join("work");
    std::fs::write(work.join("sudo"), ELSEWHERE.to_owned() + asks).unwrap();
    let line = "python3 ./sudo -u joe opencode";
    shell.start_program(line).await;
    shell.shows("Allow this?").await;
    shell.offers("screen/escape").await;
    let now = shell.now();
    let ids: Vec<&str> = now.commands.iter().map(|command| command.id.as_str()).collect();
    assert_eq!(ids, ["screen/escape", "screen/stop"]);
    let why = shell.refused(&talk, now.front, "go on", Vec::new()).await;
    assert!(why.starts_with("Nothing was sent. An agent that another program runs"), "{why}");
    shell.button("screen/stop", None).await;
    let done = shell.done(line).await;
    assert!(!done.output.contains("allowed"), "{}", done.output);
}

/// What a person writes to a program that reads by itself is no command, also when it has just ended.
#[tokio::test(flavor = "multi_thread")]
async fn late_words_for_a_database_are_not_run() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    std::fs::write(work.join("redis-cli"), "while input('db> ') != 'bye': pass\n").unwrap();
    let line = "python3 ./redis-cli";
    shell.start_program(line).await;
    shell.shows("db>").await;
    let database = shell.now().front;
    shell.say("bye", Vec::new());
    shell.done(line).await;
    let why = shell.refused(&talk, database, "touch ran", Vec::new()).await;
    assert_eq!(why, "The program changed before this arrived, so nothing was done.");
    shell.prompt().await;
    assert!(!work.join("ran").exists());
}

/// An agent that asks before it does something, with a list to move in. Enter takes the first answer.
const ASKS_FIRST: &str = r#"
import os, sys, time, tty
tty.setraw(0)
def say(*rows): sys.stdout.write("\r\n".join(rows)); sys.stdout.flush()
def got(line):
    with open("got.txt", "a") as file: file.write(line + "\n")
def read(): return os.read(0, 1).decode()
def asks(): say("\x1b[?25l", "◆  Delete the drafts?", "│  ● Allow once", "│  ○ Deny", "└", "")
def answer(over):
    got("denied" if read() == "\x1b" else "allowed")
    say("\x1b[?25h  " + over, "──────", "> ")
words = ""
say("\x1b[?2004h──────", "> ")
while True:
    one = read()
    words = (words + one).replace("\x1b[200~", "").replace("\x1b[201~", "")
    if "\x1b" in words: continue
    if one != "~": say(one.replace("\n", "\r\n  "))
    if words == "and the":
        # Before the last letter is read, and Enter comes only behind that.
        asks(); time.sleep(1); read(); words = ""; answer("over again")
    if words.endswith("\r"):
        words = words.strip().replace("\n", " ")
        got(words)
        say("", "noted " + words, "")
        if words == "clean up": asks(); answer("over")
        else: say("──────", "> ")
        words = ""
"#;

/// Enter and letters answer what an agent asks, so "no" from a phone would allow it.
#[tokio::test(flavor = "multi_thread")]
async fn words_answer_no_question_of_an_agent() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let plugins = machine.home.join(".kalareach/plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let plugin =
        "version = 2\nname = 'Careful'\n[program]\ncommands = ['asksfirst']\nagent = true\n";
    std::fs::write(plugins.join("asksfirst.toml"), plugin).unwrap();
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    std::fs::write(work.join("asksfirst"), ASKS_FIRST).unwrap();
    let got = || std::fs::read_to_string(work.join("got.txt")).unwrap_or_default();
    shell.start_program("python3 ./asksfirst").await;
    shell.shows(">").await;
    shell.say("clean up", Vec::new());
    let card = shell.carded("Delete the drafts?").await;
    let front = shell.now().front;
    let why = shell.refused(&talk, front, "no, wait", Vec::new()).await;
    assert_eq!(
        why,
        "Nothing was sent: Careful is asking something. Answer that first, with the arrows and Enter."
    );
    assert_eq!(got(), "clean up\n");
    // The words that weren't typed don't count as an answer.
    shell.tap(&card, "esc").await;
    // What it asked still stands above its box.
    shell.shows("over").await;
    shell.say("go on", Vec::new());
    shell.shows("noted go on").await;
    // Two answers under each other are no list of its own.
    shell.say("1. yes\n2. no, leave that", Vec::new());
    shell.shows("noted 1. yes 2. no, leave that").await;
    // It asks when the words are there and their Enter isn't yet.
    let why = shell.refused(&talk, front, "and then", Vec::new()).await;
    assert_eq!(
        why,
        "Typed but not sent: Careful began to ask something. Look in Terminal before you try again."
    );
    shell.button("screen/escape", None).await;
    shell.shows("over again").await;
    assert_eq!(got(), "clean up\ndenied\ngo on\n1. yes 2. no, leave that\ndenied\n");
}

/// ssh keeps this terminal raw all the time, so that only the words say that a password is asked for.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_is_no_password_on_another_computer() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let asks = r#"
there("sh", "-c", 'stty -echo; printf "[sudo] password for joe: "; read a; echo; echo "got <$a>"')
"#;
    let work = machine.home.join("work");
    std::fs::write(work.join("ssh"), ELSEWHERE.to_owned() + asks).unwrap();
    let line = "python3 ./ssh";
    shell.start_program(line).await;
    shell.shows("password for joe:").await;
    shell.say("hello", Vec::new());
    wait("the note", || {
        let not_sent = |item: Item| matches!(item.what, What::Note { text, .. } if text.starts_with("Not sent: a password"));
        shell.items().into_iter().any(not_sent).then_some(())
    })
    .await;
    shell.press("enter");
    let done = shell.done(line).await;
    assert!(done.output.contains("got <>"), "{}", done.output);
}

/// git's own process is in front, and the one that reads the keys is the editor that it runs.
#[tokio::test(flavor = "multi_thread")]
async fn an_editor_that_git_runs_gets_its_own_buttons_and_no_enter() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("git init -q .").await;
    let work = machine.home.join("work");
    let vim = r#"
import os, sys, tty
tty.setraw(0)
os.write(1, b"\x1b[?1049h~ a message")
got = b""
while not got.endswith(b"\x1b:wq\r"):
    got += os.read(0, 64)
os.write(1, b"\x1b[?1049l")
open(sys.argv[1], "w").write(repr(got))
"#;
    std::fs::write(work.join("vim"), vim).unwrap();
    let commit = "git -c user.name=a -c user.email=a@b.c -c core.editor='python3 ./vim' commit \
                  --allow-empty";
    shell.start_program(commit).await;
    shell.offers("vim/save-quit").await;
    shell.shows("a message").await;
    shell.say("words", Vec::new());
    tokio::time::sleep(Duration::from_secs(1)).await;
    shell.button("vim/save-quit", None).await;
    shell.done(commit).await;
    shell.prompt().await;
    let done = shell.run("git log --format=%s").await;
    assert_eq!(done.output.trim(), r"b'words\x1b:wq\r'");
}

/// A nano that shows no keys asks in its last row. In every nano one letter answers whether to save,
/// so only a yes or a no goes in there.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_nano_without_its_keys_opens_files_and_keeps_changes() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    std::fs::write(work.join("notes.txt"), "first line\n").unwrap();
    std::fs::write(work.join("more.txt"), "third line\n").unwrap();
    for line in ["nano --nohelp notes.txt", "nano notes.txt"] {
        shell.start_program(line).await;
        shell.offers("nano/save").await;
        shell.shows("first line").await;
        let more = shell.upload(&work.join("more.txt"), "more.txt").await;
        let more_at = more.file.path.clone();
        shell.say("", vec![more]);
        shell.shows("third line").await;
        shell.button("nano/exit", None).await;
        shell.shows("first line").await;
        let _ = std::fs::remove_file(more_at);

        shell.say("new and ", Vec::new());
        shell.shows("new and first line").await;
        shell.button("nano/exit", None).await;
        shell.offers("nano/yes").await;
        let why = shell.refused(&talk, shell.now().front, "no, wait", Vec::new()).await;
        assert_eq!(why, "nano asks for yes or no. Answer that first.");
        shell.say("Yes", Vec::new());
        shell.offers("nano/ok").await;
        // Another name takes the place of the one that is there.
        shell.say("other.txt", Vec::new());
        // Then nano asks whether that is meant.
        shell.button("nano/yes", None).await;
        shell.done(line).await;
        shell.prompt().await;
        let done = shell.run("cat other.txt; rm other.txt; cat notes.txt").await;
        assert_eq!(done.output.trim(), "new and first line\nfirst line", "{line}");
    }
}

/// A list that is moved in with the cursor out of sight, as `gh` and `npm create` draw one.
const PICK: &str = r#"
import os, termios, tty
before = termios.tcgetattr(0)
tty.setraw(0)
os.write(1, b"\x1b[?25l? Pick a colour\r\n> red\r\n  green\r\n")
key = os.read(0, 8)
termios.tcsetattr(0, termios.TCSADRAIN, before)
os.write(1, b"\x1b[?25hgot " + key.hex().encode() + b"\r\n")
"#;

/// Takes its keys one at a time, says nothing about them until it is stopped, and then says which.
const QUIET: &str = r#"
import os, tty
tty.setcbreak(0)
os.write(1, b"Go on? [y/N] ")
got = b""
try:
    while True:
        got += os.read(0, 8)
except KeyboardInterrupt:
    os.write(1, b"\r\ngot " + got.hex().encode() + b".\r\n")
"#;

/// What a card for something asked in the terminal holds.
struct Card {
    ask: String,
    text: String,
    keys: Vec<String>,
    rows: usize,
    seen: u64,
}

impl Shell {
    fn card(&self) -> Option<Card> {
        let cards = self.phone.cards.lock().unwrap();
        let asks = cards.iter().flat_map(|card| &card.asks);
        asks.filter(|ask| ask.session == self.session).find_map(|ask| match &ask.what {
            AskWhat::InTerminal { text, keys, rows, seen, .. } => {
                let (ask, text, keys) = (ask.id.clone(), text.clone(), keys.clone());
                Some(Card { ask, text, keys, rows: rows.len(), seen: *seen })
            }
            _ => None,
        })
    }

    async fn carded(&self, text: &str) -> Card {
        wait(text, || self.card().filter(|card| card.text == text)).await
    }

    /// At the prompt again after the command of this line, as the phone hears it, with no card.
    async fn over(&self, line: &str) {
        // A long line is cut short there.
        let start = &line[..line.len().min(20)];
        wait(&format!("{line} over"), || {
            let now = self.now();
            (now.state == SessionState::Idle && now.detail.starts_with(start)).then_some(())
        })
        .await;
        wait("no card", || self.card().is_none().then_some(())).await;
    }

    /// Presses the button of a row, as under a message that waits.
    async fn row(&self, command: &str, item: &str) {
        let front = self.now().front;
        let (machine, session) = (self.machine.clone(), self.session.clone());
        let (command, item) = (command.to_owned(), Some(item.to_owned()));
        let ran = self.core.run(machine, session, front, command, item).await;
        ran.expect("the button");
    }

    async fn tap(&self, card: &Card, key: &str) {
        let answer = Answer::Key { key: key.to_owned(), seen: card.seen };
        let tap = self.core.answer(self.machine.clone(), card.ask.clone(), answer);
        tap.await.expect(key);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_in_the_line_is_put_in_front_of_the_person() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;

    // A question in a line: the card says it, with what to press, and the session needs the person.
    // Of a full screen it shows the end only: more wouldn't fit, and a phone would hold its
    // buttons back.
    let line = r#"bash -c 'seq 60; read -p "Delete it? [y/N] " a; echo got-$a'"#;
    shell.say(line, Vec::new());
    let card = shell.carded("Delete it? [y/N]").await;
    assert_eq!(card.keys, ["y", "n", "enter"]);
    assert_eq!(card.rows, 7);
    wait("needs you", || {
        let needs = matches!(shell.now().state, SessionState::NeedsYou { .. });
        (needs && shell.now().line == "Delete it? [y/N]").then_some(())
    })
    .await;
    shell.tap(&card, "y").await;
    let done = shell.done(line).await;
    assert!(done.output.trim_end().ends_with("got-y"), "{}", done.output);
    shell.over(line).await;

    // Where one key is read, no Enter goes with it: that would answer the next question, which
    // gets a card of its own.
    let line = r#"bash -c 'read -rsn1 -p "Build it? [y/N] " a; echo; read -p "Name it: " b; echo got-$a-$b'"#;
    shell.say(line, Vec::new());
    let card = shell.carded("Build it? [y/N]").await;
    shell.tap(&card, "y").await;
    let next = shell.carded("Name it:").await;
    assert_ne!(next.ask, card.ask);
    shell.say("kala", Vec::new());
    let done = shell.done(line).await;
    assert!(done.output.trim_end().ends_with("got-y-kala"), "{}", done.output);
    shell.over(line).await;

    // A menu is moved in with the arrows.
    std::fs::write(machine.home.join("work/pick.py"), PICK).unwrap();
    shell.say("python3 pick.py", Vec::new());
    let card = shell.carded("Pick a colour").await;
    assert_eq!(card.keys, ["up", "down", "left", "right", "enter", "esc"]);
    shell.tap(&card, "down").await;
    let done = shell.done("python3 pick.py").await;
    assert!(done.output.trim_end().ends_with("got 1b5b42"), "{}", done.output);
    shell.over("python3 pick.py").await;

    // A key that answers goes in once, however long the program says nothing about it. Meanwhile
    // the command waits, which is when an app has no Stop button of its own.
    std::fs::write(machine.home.join("work/quiet.py"), QUIET).unwrap();
    shell.say("python3 quiet.py", Vec::new());
    let card = shell.carded("Go on? [y/N]").await;
    // Only the card answers: the row's own y would send Enter behind it.
    wait("no y in the row", || {
        let row = shell.now().commands;
        let has = |id: &str| row.iter().any(|command| command.id == id);
        (has("shell/stop") && !has("shell/yes") && !has("shell/no")).then_some(())
    })
    .await;
    shell.tap(&card, "y").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let again = Answer::Key { key: "y".to_owned(), seen: card.seen };
    let again = shell.core.answer(shell.machine.clone(), card.ask.clone(), again).await;
    assert!(again.is_err(), "the same key went in twice");
    shell.button("shell/stop", None).await;
    let done = shell.done("python3 quiet.py").await;
    assert!(done.output.contains("got 79."), "{}", done.output);
    shell.over("python3 quiet.py").await;

    // The same where the answer was given at the computer.
    shell.say("python3 quiet.py", Vec::new());
    shell.carded("Go on? [y/N]").await;
    let holder = machine.home.join(".kalareach/run/s").join(&shell.session);
    let mut desk = kr_hold::Conn::connect(&holder, "desk", true).unwrap();
    desk.attach(kr_hold::From::Now).unwrap();
    desk.sender().unwrap().input(1, b"y").unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    if let Some(card) = shell.card() {
        let again = Answer::Key { key: "y".to_owned(), seen: card.seen };
        let again = shell.core.answer(shell.machine.clone(), card.ask, again).await;
        assert!(again.is_err(), "a second key went in");
    }
    drop(desk);
    shell.button("shell/stop", None).await;
    let done = shell.done("python3 quiet.py").await;
    assert!(done.output.contains("got 79."), "{}", done.output);
    shell.over("python3 quiet.py").await;

    // And where it was given on a phone, in the Terminal, with the keys below the conversation or
    // as a message: on the card that was up then, and on the one that is there while the program
    // says nothing.
    let terminal = shell.terminal();
    for way in ["terminal", "key", "message"] {
        shell.say("python3 quiet.py", Vec::new());
        let old = shell.carded("Go on? [y/N]").await;
        match way {
            "terminal" => terminal.type_in(b"y".to_vec()),
            "key" => shell.press("y"),
            _ => shell.say("y", Vec::new()),
        }
        for after in [300, 3000] {
            tokio::time::sleep(Duration::from_millis(after)).await;
            let card = if after == 300 { None } else { shell.card() };
            let (ask, seen) =
                card.map_or((old.ask.clone(), old.seen), |card| (card.ask, card.seen));
            let again = Answer::Key { key: "y".to_owned(), seen };
            let again = shell.core.answer(shell.machine.clone(), ask, again).await;
            assert!(again.is_err(), "a second key went in after the {way}, {after} ms");
        }
        shell.button("shell/stop", None).await;
        let done = shell.done("python3 quiet.py").await;
        assert_eq!(done.output.matches("79").count(), 1, "{}", done.output);
        shell.over("python3 quiet.py").await;
    }
    terminal.stop();

    // A line that the shell doesn't run, as with a quote left open: the card says so, and nothing
    // said next is added to it unseen.
    shell.say("echo 'half", Vec::new());
    let card = shell.carded("Not run yet: the shell waits for more").await;
    assert_eq!(card.keys, ["enter", "ctrl+c"]);
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("echo lost", Vec::new());
    let refusal = || shell.phone.refused.lock().unwrap().as_ref()?.first().cloned();
    let (said, why) = wait("the refusal", refusal).await;
    assert!(why.starts_with("Nothing was sent"), "{why}");
    talk.cancel(said);
    wait("the refusal to go", || (*shell.phone.failed.lock().unwrap() == 0).then_some(())).await;
    *shell.phone.refused.lock().unwrap() = None;
    // The line is given up, and the next one stands alone.
    shell.tap(&card, "ctrl+c").await;
    wait("no card", || shell.card().is_none().then_some(())).await;
    shell.say("echo whole", Vec::new());
    let done = shell.done("echo whole").await;
    assert_eq!(done.output.trim(), "whole");
    shell.over("echo whole").await;
    // A line that goes on by design takes the next one as its rest.
    shell.say("echo on-and-on |", Vec::new());
    shell.carded("Not run yet: the shell waits for more").await;
    shell.say("cat", Vec::new());
    wait("both ran as one", || {
        let ran = shell.items().into_iter().any(
            |item| matches!(item.what, What::Ran { output, .. } if output.trim() == "on-and-on"),
        );
        ran.then_some(())
    })
    .await;
    shell.over("echo on-and-on").await;
    // A line that the shell can't read runs nothing, and what the shell said is shown: in the
    // conversation, or on the card where the shell keeps such a line, as fish does.
    shell.say("echo )(", Vec::new());
    wait("why it wasn't run", || {
        let told = shell.items().into_iter().any(|item| {
            matches!(item.what, What::Note { text, bad: true } if text.starts_with("Not run: "))
        });
        let kept = shell.card().is_some_and(|card| card.text.starts_with("Not run: "));
        (told || kept).then_some(())
    })
    .await;
}

/// The phones have rung for it, and show since when it waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_of_a_command_is_the_same_one_after_a_restart() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let ask = r#"read -p "Delete it? [y/N] ""#;
    let line = format!("bash -c '{ask} a; {ask} b; echo got-$a-$b'");
    shell.say(&line, Vec::new());
    let card = shell.carded("Delete it? [y/N]").await;
    let since = || match shell.now().state {
        SessionState::NeedsYou { since } => Some(since),
        _ => None,
    };
    let first = wait("needs you", since).await;
    for crash in [false, true] {
        // Longer than it takes until a question is kept, and then until one is up.
        tokio::time::sleep(Duration::from_secs(4)).await;
        match crash {
            true => machine.kill(),
            false => machine.restart(),
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(shell.carded("Delete it? [y/N]").await.ask, card.ask);
        assert_eq!(wait("needs you", since).await, first);
    }

    // It takes its answer, and what is asked behind it in the same words is another question.
    shell.tap(&card, "y").await;
    let next = wait("the next question", || shell.card().filter(|now| now.ask != card.ask)).await;
    assert!(wait("needs you", since).await > first);
    shell.tap(&next, "n").await;
    let done = shell.done(&line).await;
    assert!(done.output.trim_end().ends_with("got-y-n"), "{}", done.output);
}

/// The answer to the one before may still be on its way.
#[tokio::test(flavor = "multi_thread")]
async fn the_same_question_of_another_program_is_another_one() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    // Asks in an empty screen, and gives up once there is a file of this name.
    let ask = "printf '\\033[2J\\033[HDelete it? [y/N] '
until read -t 1 answer; do [ -e \"$1\" ] && exit; done
echo \"$1 got $answer\"
";
    std::fs::write(machine.home.join("ask"), ask).unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let line = "bash ~/ask ~/one; bash ~/ask ~/two; bash ~/ask ~/three";
    shell.say(line, Vec::new());
    let first = shell.carded("Delete it? [y/N]").await;
    std::fs::write(machine.home.join("one"), "").unwrap();
    let other = |before: &str| shell.card().filter(|now| now.ask != before);
    let second = wait("the second question", || other(&first.ask)).await;
    // Longer than it takes until a question is kept.
    tokio::time::sleep(Duration::from_secs(4)).await;
    machine.kill_and(|home| {
        std::fs::write(home.join("two"), "").unwrap();
        std::thread::sleep(Duration::from_secs(2));
    });
    let third = wait("the third question", || other(&second.ask)).await;
    assert_ne!(third.ask, first.ask);
    shell.tap(&third, "y").await;
    let done = shell.done(line).await;
    assert!(done.output.trim_end().ends_with("/three got y"), "{}", done.output);
}

/// The phones wait after a start for what was asked before it, but not for what is over by then.
#[tokio::test(flavor = "multi_thread")]
async fn the_phones_wait_for_no_question_that_another_program_asks_now() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    // Asks in an empty screen, and gives up once there is a file of this name.
    let ask = "printf '\\033[2J\\033[HDelete it? [y/N] '
until read -t 1 answer; do [ -e \"$1\" ] && exit; done
echo \"$1 got $answer\"
";
    std::fs::write(machine.home.join("ask"), ask).unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let line = match shell.name.as_str() {
        "fish" => "for it in 1 2 3 4; bash ~/ask ~/$it; end",
        _ => "for it in 1 2 3 4; do bash ~/ask ~/$it; done",
    };
    shell.say(line, Vec::new());
    let mut card = shell.carded("Delete it? [y/N]").await;
    // A busy computer may take long for something else, but not each time.
    let mut soonest = Duration::MAX;
    for round in 1..4 {
        machine.restart_after(|home| {
            std::fs::write(home.join(round.to_string()), "").unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        let started = Instant::now();
        let late = Answer::Key { key: "n".to_owned(), seen: card.seen };
        let late = shell.core.answer(shell.machine.clone(), card.ask.clone(), late);
        let other = || shell.card().filter(|now| now.ask != card.ask);
        let (late, next) = tokio::join!(late, wait("the next question", other));
        soonest = soonest.min(started.elapsed());
        assert!(late.is_err(), "round {round}");
        assert!(shell.phone.gone.lock().unwrap().contains(&card.ask), "round {round}");
        card = next;
    }
    shell.tap(&card, "y").await;
    let done = shell.done(line).await;
    assert!(done.output.trim_end().ends_with("/4 got y"), "{}", done.output);
    assert!(!done.output.contains("got n"), "{}", done.output);
    assert!(soonest < Duration::from_secs(4), "{soonest:?}");
}

/// One ring for one question, whatever else the command starts and ends while it stands. The title
/// that it writes makes each of the first rounds a new look at the screen.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_stays_the_same_while_programs_come_and_go() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let ask = "printf 'Go on? [y/N] '
until read -t 1 answer; do
    n=$((n + 1))
    /bin/date >/dev/null
    sleep 0.3
    [ $n -gt 5 ] || printf '\\033]2;round %s\\007' $n
done < /dev/tty
echo got $answer
";
    std::fs::write(machine.home.join("ask"), ask).unwrap();
    let busy = "(while [ ! -e ~/over ]; do sleep 0.3; done) &\nbash ~/ask\n";
    std::fs::write(machine.home.join("outer"), busy).unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    // By itself, from a child of a script, and behind a pipe whose first program ends meanwhile.
    for line in ["bash ~/ask", "bash ~/outer", "sleep 6 | bash ~/ask"] {
        shell.prompt().await;
        shell.say(line, Vec::new());
        let card = shell.carded("Go on? [y/N]").await;
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            let now = shell.card().map(|card| card.ask);
            assert_eq!(now.as_ref(), Some(&card.ask), "{line}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        shell.tap(&card, "y").await;
        std::fs::write(machine.home.join("over"), "").unwrap();
        let done = shell.done(line).await;
        assert!(done.output.trim_end().ends_with("got y"), "{line}: {}", done.output);
    }
}

/// A list that the shell's line opens, as fzf on Ctrl+R, runs in the shell's own group. The phone
/// shows it as it is, and what is said picks from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_list_that_the_shell_opens_shows_as_a_screen() {
    if std::process::Command::new("fzf").arg("--version").output().is_err() {
        return;
    }
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let working = || matches!(shell.now().state, SessionState::Working { .. }).then_some(());

    // For a command line, which waits for the person.
    let line = "echo got $(seq 100 102 | fzf --height 5)";
    shell.start_program(line).await;
    shell.shows("101").await;
    wait("waiting for the pick", || (shell.now().state == SessionState::Idle).then_some(())).await;
    shell.offers("screen/quit").await;
    let offered = shell.now().commands;
    assert!(offered.iter().all(|command| command.id.starts_with("screen/")), "{offered:?}");
    shell.say("101", Vec::new());
    let done = shell.done(line).await;
    assert!(done.output.contains("got 101"), "{:?}", done.output);
    shell.back().await;
    shell.offers("start/nano").await;

    // From a key at the prompt: the line that is picked is a command of its own.
    let bind = match shell.name.as_str() {
        "zsh" => {
            r#"pick() { BUFFER="sleep 3; echo got $(seq 100 102 | fzf --height 5)"; zle accept-line }; zle -N pick; bindkey '^G' pick"#
        }
        "bash" => {
            r#"pick() { READLINE_LINE="sleep 3; echo got $(seq 100 102 | fzf --height 5)"; }; bind -x '"\C-x\C-p": pick'; bind '"\C-g": "\C-x\C-p\C-m"'"#
        }
        _ => return,
    };
    shell.run(bind).await;
    // Ctrl+T prints the mark that a command starts, as a busy computer reads it late.
    let mark = machine.home.join("mark");
    std::fs::write(&mark, format!("\x1b]133;C;aid={}\x07", shell.session)).unwrap();
    let mark = mark.display();
    let late = format!(
        "export FZF_DEFAULT_OPTS='--bind \"ctrl-t:execute-silent(cat {mark} > /dev/tty)\"'"
    );
    shell.run(&late).await;
    let size = TermSize { cols: 80, rows: 24 };
    let terminal = shell.core.terminal(
        shell.machine.clone(),
        shell.session.clone(),
        size,
        shell.phone.clone(),
    );
    let before = shell.now().front;
    terminal.type_in(b"\x07".to_vec());
    wait("the list", || (shell.now().front != before).then_some(())).await;
    shell.offers("screen/quit").await;
    let before = shell.now().active;
    terminal.type_in(b"\x14".to_vec());
    wait("the late mark", || (shell.now().active != before).then_some(())).await;
    shell.offers("screen/quit").await;
    wait("the list again", || (shell.now().state == SessionState::Idle).then_some(())).await;
    shell.say("102", Vec::new());
    wait("the picked line at work", working).await;
    // Also once kr has looked at what is in front again.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(working().is_some(), "{:?}", shell.now().state);
    shell.done("sleep 3; echo got 102").await;
}

/// What a person allows is what they saw. A question keeps its number for as long as it reads the
/// same, also over a restart; one that reads differently is another question.
#[tokio::test(flavor = "multi_thread")]
async fn a_yes_is_only_for_what_was_shown() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let price = machine.home.join("work/price");
    let costs = |money: &str| std::fs::write(&price, format!("price = 10 {money}\n")).unwrap();
    costs("euros");
    // A program that is taken for Claude Code by its name, and that asks to change the file.
    let claude = machine.home.join("claude");
    let script = r#"#!/usr/bin/env python3
import json, os, subprocess, sys
# Started once more for the list of its commands.
if len(sys.argv) > 1:
    sys.exit()
home = os.environ["HOME"]
event = {"hook_event_name": "PermissionRequest", "session_id": "a", "cwd": home + "/work",
         "tool_name": "Edit", "permission_mode": "default",
         "tool_input": {"file_path": home + "/work/price", "old_string": "10", "new_string": "20"}}
def ask(decision):
    said = subprocess.run([home + "/.kalareach/bin/kr", "hook", "claude"], input=json.dumps(event),
                          capture_output=True, text=True).stdout
    with open(home + "/" + decision, "w") as f:
        f.write(said)
ask("decision")
event |= {"tool_name": "Write", "tool_input": {"file_path": home + "/work/new", "content": "a\n"}}
ask("decision-2")
input()
"#;
    std::fs::write(&claude, script).unwrap();
    std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    shell.start_program(claude.to_str().unwrap()).await;

    // The one question that waits, once the phone is connected to a `kr` that has it.
    let asked = |other_than: &str| {
        let cards = shell.phone.cards.lock().unwrap();
        let card = cards.first().filter(|card| card.link == MachineLink::Connected)?;
        card.asks.first().filter(|ask| ask.id != other_than).cloned()
    };
    let reads = |ask: &kr_wire::Ask, money: &str| {
        let kr_wire::AskWhat::Permission { diff: Some(diff), .. } = &ask.what else {
            panic!("{ask:?}")
        };
        diff.contains(&format!("+price = 20 {money}"))
    };
    let allow = |id: String| {
        let (core, machine) = (shell.core.clone(), shell.machine.clone());
        async move { core.answer(machine, id, kr_wire::Answer::Allow { always: None }).await }
    };
    let refused = |answer: Result<(), Trouble>| match answer {
        Err(Trouble::Refused { text, .. }) => text,
        other => panic!("{other:?}"),
    };

    let first = wait("the question", || asked("")).await;
    assert!(reads(&first, "euros"), "{first:?}");

    // While `kr` restarts, the file changes: the old notification must not allow the new text.
    machine.restart_after(|_| costs("pounds"));
    let second =
        wait("the question as it reads now", || asked("").filter(|ask| reads(ask, "pounds"))).await;
    let why = refused(allow(first.id.clone()).await);
    assert_eq!(why, "It doesn't wait for an answer any more.");
    assert_ne!(second.id, first.id);

    // The same while `kr` runs.
    costs("francs");
    let why = refused(allow(second.id.clone()).await);
    assert_eq!(why, "The file changed. Look again.");
    let third = wait("the question again", || asked(&second.id)).await;
    assert!(reads(&third, "francs"), "{third:?}");
    assert!(third.changed.starts_with("The file changed. Look again. "), "{third:?}");
    assert!(std::fs::read_to_string(machine.home.join("decision")).is_err(), "nothing was allowed");

    // A restart alone changes nothing: the number stays, and so an old notification still works.
    machine.restart();
    let same = wait("the question after a restart", || asked("")).await;
    assert_eq!(same.id, third.id);
    allow(third.id.clone()).await.expect("allowed");
    let decision = machine.home.join("decision");
    wait("the decision", || {
        std::fs::read_to_string(&decision).ok().filter(|said| said.contains("\"allow\""))
    })
    .await;

    // A new file, where somebody has made one by now: it isn't written over by a yes for a new one.
    let new = wait("the question for a new file", || asked(&third.id)).await;
    let made = machine.home.join("work/new");
    std::fs::write(&made, "from the desk\n").unwrap();
    let why = refused(allow(new.id.clone()).await);
    assert_eq!(why, "The file changed. Look again.");
    let now = wait("the question once more", || asked(&new.id)).await;
    assert!(std::fs::read_to_string(machine.home.join("decision-2")).is_err());
    allow(now.id.clone()).await.expect("allowed");
}

/// An agent also links what the person gave it, as Claude Code does with an attached picture, which it
/// keeps in a folder of its own. That is nothing that the agent has made.
#[tokio::test(flavor = "multi_thread")]
async fn what_an_agent_only_links_gets_no_card() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    for name in ["before.png", "given.png"] {
        std::fs::write(work.join(name), "png").unwrap();
    }
    let link = |name: &str| {
        format!(r#"printf '\033]8;;file://%s\007a picture\033]8;;\007\n' "$PWD/{name}""#)
    };
    let files = || -> Vec<String> {
        let all = shell.items().into_iter();
        all.filter_map(|item| match item.what {
            What::File { file } => Some(file.name),
            _ => None,
        })
        .collect()
    };
    shell.run(&link("before.png")).await;
    wait("the picture of another program", || (files() == ["before.png"]).then_some(())).await;

    let claude = machine.home.join("claude");
    let script = r#"#!/usr/bin/env python3
import os, sys, time
# Started once more for the list of its commands.
if len(sys.argv) > 1:
    sys.exit()
while not os.path.exists("go"):
    time.sleep(0.05)
print("\033]8;;file://" + os.getcwd() + "/given.png\007[Image #1]\033]8;;\007", flush=True)
open("linked", "w").close()
input()
"#;
    std::fs::write(&claude, script).unwrap();
    std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    shell.start_program(claude.to_str().unwrap()).await;
    wait("Claude Code in front", || (shell.now().app.as_deref() == Some("claude")).then_some(()))
        .await;
    std::fs::write(work.join("go"), "").unwrap();
    wait("the link", || work.join("linked").exists().then_some(())).await;
    // Longer than a look at the file takes.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(files(), ["before.png"]);
}

/// The desk and the phone answer in the same moment, while the file changes under the question. It
/// is over once, on both sides, and a yes from the phone never counts for what it didn't show.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_both_answer_is_over_once() {
    const ROUNDS: usize = 24;
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let price = machine.home.join("work/price");
    let costs = |money: &str| std::fs::write(&price, format!("price = 10 {money}\n")).unwrap();
    costs("euros");
    // Claude Code's part: it says what it will do, asks, and at the desk's answer either has done
    // it or, after a no, ends the hook.
    let claude = machine.home.join("claude");
    let script = r#"#!/usr/bin/env python3
import json, os, subprocess, sys, time
# Started once more for the list of its commands.
if len(sys.argv) > 1:
    sys.exit()
home = os.environ["HOME"]
def hook(name, **more):
    event = {"hook_event_name": name, "session_id": "a", "cwd": home + "/work", "tool_name": "Edit",
             "permission_mode": "default", "tool_input": edit, **more}
    process = subprocess.Popen([home + "/.kalareach/bin/kr", "hook", "claude"], text=True,
                               stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    process.stdin.write(json.dumps(event))
    process.stdin.close()
    return process
def until(file):
    while not os.path.exists(f"{home}/{file}"):
        time.sleep(0.0005)
for n in range(ROUNDS):
    until(f"round-{n}")
    call = f"call-{n}"
    edit = {"file_path": home + "/work/price", "old_string": "10", "new_string": f"2{n:02}"}
    hook("PreToolUse", tool_use_id=call).wait()
    asks = hook("PermissionRequest")
    until(f"desk-{n}")
    if n % 2:
        asks.kill()
    else:
        hook("PostToolUse", tool_use_id=call, tool_response={}).wait()
        asks.kill()
    with open(f"{home}/part-{n}", "w") as f:
        f.write(asks.stdout.read())
    os.rename(f"{home}/part-{n}", f"{home}/said-{n}")
input()
"#;
    std::fs::write(&claude, script.replace("ROUNDS", &ROUNDS.to_string())).unwrap();
    std::fs::set_permissions(&claude, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    shell.start_program(claude.to_str().unwrap()).await;

    // Without the box of the real one, its screen looks as if it asked something there.
    let asks = || -> Option<Vec<kr_wire::Ask>> {
        let asks = shell.phone.cards.lock().unwrap().first()?.asks.clone();
        Some(
            asks.into_iter()
                .filter(|ask| !matches!(ask.what, AskWhat::InTerminal { .. }))
                .collect(),
        )
    };
    for n in 0..ROUNDS {
        shell.phone.over.lock().unwrap().clear();
        std::fs::write(machine.home.join(format!("round-{n}")), "").unwrap();
        let new = format!("2{n:02}");
        let ask = wait("the question", || {
            asks()?.into_iter().find(|ask| format!("{:?}", ask.what).contains(&new))
        })
        .await;
        let changes = n % 4 < 2;
        costs(if changes { "pounds" } else { "euros" });
        // From well before the phone's answer to well after it.
        let desk = Duration::from_micros(1_000 * (n as u64 / 2));
        let answers = {
            let (core, machine) = (shell.core.clone(), shell.machine.clone());
            let id = ask.id.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(4)).await;
                core.answer(machine, id, Answer::Allow { always: None }).await
            })
        };
        tokio::time::sleep(desk).await;
        std::fs::write(machine.home.join(format!("desk-{n}")), "").unwrap();
        let answered = answers.await.unwrap();
        let said = machine.home.join(format!("said-{n}"));
        let said = wait("what Claude Code heard", || std::fs::read_to_string(&said).ok()).await;
        if changes {
            assert!(answered.is_err() && said.is_empty(), "round {n}: {answered:?}, {said}");
        }
        wait("the end of the question", || asks().filter(Vec::is_empty)).await;
        let row = format!("call-{n}/ask");
        let reply = wait("the answer in the conversation", || {
            let mut rows = shell.items().into_iter().filter(|item| item.id == row);
            match (rows.next()?.what, rows.next()) {
                (What::Asked { reply, .. }, None) => reply,
                other => panic!("round {n}: {other:?}"),
            }
        })
        .await;
        let known = ["Allowed", "Denied at the computer", "Answered at the computer"];
        // Ended just as the phone's answer came to it, the hook can't say any more whether it has
        // printed that. After a yes at the desk Claude Code tells of the call.
        let unsure = n % 2 == 1 && reply == "Allowed, but it may not have arrived";
        assert!(known.contains(&reply.as_str()) || unsure, "round {n}: {reply}");
        // And every phone hears who it was, the one that was too late among them. Where that one
        // was told to look again, and the desk was faster than the new card, the old card is just
        // gone. It is too where nobody can say who it was, and the one that answered hears that.
        if unsure {
            assert!(answered.is_err(), "round {n}: {answered:?}");
        } else if !(changes && reply == "Answered at the computer") {
            // One that was told to look again has a new card, with another id. The card for what is
            // on the screen is over too, and says no more than that it closed.
            let ours = |(id, over): &(String, AskOver)| match over {
                AskOver::Answered { reply, .. } => *id == ask.id || changes && reply != "Closed",
                _ => false,
            };
            let over = wait("who it was", || {
                let all = shell.phone.over.lock().unwrap();
                all.iter().find(|over| ours(over)).map(|(_, over)| over.clone())
            })
            .await;
            let by = matches!(&over, AskOver::Answered { by: Some(_), .. });
            assert_eq!(by, answered.is_ok(), "round {n}: {reply}, {over:?}, {answered:?}");
        }
        // It must not come back.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(asks(), Some(Vec::new()), "round {n}");
        costs("euros");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_waits_for_the_command_that_runs() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let said = |text: &str| {
        shell.items().into_iter().rev().find_map(|item| match item.what {
            What::Said { text: found, queued, held, .. } if found == text => {
                Some((item.id, queued, held))
            }
            _ => None,
        })
    };
    let working = |line: &str| shell.works(line);

    // A line that was on its way while a command ran, and arrives after it has ended, runs at the
    // prompt: it was sent to wait for that.
    shell.say("sleep 3", Vec::new());
    wait("sleep runs", || working("sleep 3")).await;
    let seen = shell.now().front;
    shell.done("sleep 3").await;
    shell.over("sleep 3").await;
    assert!(shell.now().front > seen, "the phone's view is not old");
    let (machine, session) = (shell.machine.clone(), shell.session.clone());
    shell.core.say(machine, session, seen, "echo on-the-way".to_owned(), Vec::new(), When::Queue);
    let done = shell.done("echo on-the-way").await;
    assert_eq!(done.output.trim(), "on-the-way");
    shell.over("echo on-the-way").await;

    // Two lines while a command runs that reads nothing: both wait, and then run in their order.
    let reads_nothing = "printf Loading; sleep 7; echo ' files'";
    shell.say(reads_nothing, Vec::new());
    wait("it runs", || working(reads_nothing)).await;
    shell.say("echo fi''rst-2", Vec::new());
    shell.say("echo second", Vec::new());
    wait("they wait", || {
        let both = [said("echo fi''rst-2")?, said("echo second")?];
        both.iter().all(|(_, queued, held)| *queued && !held).then_some(())
    })
    .await;
    let first = shell.done("echo fi''rst-2").await;
    assert_eq!(first.output.trim(), "first-2");
    let second = shell.done("echo second").await;
    assert_eq!(second.output.trim(), "second");
    // The terminal showed the line at once, but it is no output of the command that didn't read it.
    assert_eq!(shell.done(reads_nothing).await.output, "Loading files");
    // The command took the place of the row that waited.
    assert!(first.id.starts_with("line-") && second.id.starts_with("line-"), "{}", first.id);
    let titles: Vec<String> = shell
        .items()
        .into_iter()
        .filter_map(|item| match item.what {
            What::Ran { title, .. } => Some((item.place, title)),
            _ => None,
        })
        .collect::<std::collections::BTreeMap<_, _>>()
        .into_values()
        .collect();
    assert_eq!(titles[2..], [reads_nothing, "echo fi''rst-2", "echo second"]);
    shell.over("echo second").await;

    // The shell's own wait, with no program in front: the shell takes the line at its next prompt,
    // and the command stands in the place of the row, not beside it.
    if shell.name != "fish" {
        let own = "t=$((SECONDS+3)); while [ $SECONDS -lt $t ]; do :; done";
        shell.say(own, Vec::new());
        wait("it runs", || working(own)).await;
        shell.say("echo tak''en", Vec::new());
        let done = shell.done("echo tak''en").await;
        assert_eq!(done.output.trim(), "taken");
        assert!(done.id.starts_with("line-"), "{}", done.id);
        shell.over("echo tak''en").await;
        assert!(said("echo tak''en").is_none(), "the line stands twice");
    }

    let printed = |text: &str| {
        shell
            .items()
            .into_iter()
            .any(|item| matches!(item.what, What::Ran { output, .. } if output.contains(text)))
            .then_some(())
    };
    // A program that reads gets the line itself.
    let line = r#"bash -c 'sleep 1; read -p "Name: " x; echo got-$x'"#;
    shell.say(line, Vec::new());
    wait("it asks", || printed("Name:")).await;
    shell.say("kala", Vec::new());
    let done = shell.done(line).await;
    assert!(done.output.contains("got-kala"), "{}", done.output);
    wait("nothing waits", || said("kala").is_none_or(|row| !row.1).then_some(())).await;
    shell.over("bash -c 'sleep").await;

    // Stop holds what waits: nothing of it runs until the person says so.
    shell.say("sleep 30", Vec::new());
    wait("sleep runs", || working("sleep 30")).await;
    shell.say("echo he''ld-4", Vec::new());
    shell.say("echo dropped", Vec::new());
    wait("they wait", || said("echo dropped").filter(|row| row.1)).await;
    shell.press("ctrl+c");
    let held = wait("held", || said("echo he''ld-4").filter(|row| row.2)).await;
    let dropped = wait("held", || said("echo dropped").filter(|row| row.2)).await;
    shell.over("sleep 30").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let ran = |title: &str| {
        shell
            .items()
            .iter()
            .any(|item| matches!(&item.what, What::Ran { title: t, .. } if t == title))
    };
    assert!(!ran("echo he''ld-4") && !ran("echo dropped"), "a held line ran");
    shell.row("held/delete", &dropped.0).await;
    wait("gone", || said("echo dropped").is_none().then_some(())).await;
    shell.row("held/send", &held.0).await;
    let done = shell.done("echo he''ld-4").await;
    assert_eq!(done.output.trim(), "held-4");
    shell.over("echo he''ld-4").await;

    // A program that was busy and reads later gets what is sent once it has printed again.
    let line = r#"bash -c 'sleep 7; echo ready; read x; echo got-$x'"#;
    shell.say(line, Vec::new());
    wait("it runs", || working(line)).await;
    shell.say("echo early", Vec::new());
    wait("early waits", || said("echo early").filter(|row| row.1)).await;
    wait("it has printed", || printed("ready")).await;
    shell.say("late", Vec::new());
    let done = shell.done(line).await;
    assert!(done.output.contains("got-late"), "{}", done.output);
    let done = shell.done("echo early").await;
    assert_eq!(done.output.trim(), "early");
    shell.over("echo early").await;

    // Stop on the card of an unfinished line holds what waits behind it.
    shell.say("sleep 6", Vec::new());
    wait("sleep runs", || working("sleep 6")).await;
    shell.say("echo 'open", Vec::new());
    shell.say("echo behind", Vec::new());
    let card = shell.carded("Not run yet: the shell waits for more").await;
    shell.tap(&card, "ctrl+c").await;
    wait("held", || said("echo behind").filter(|row| row.2)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!ran("echo behind"), "a held line ran");
}

/// What comes from the phone is typed at the prompt, where the desk may have left a half-typed line,
/// a key that waits for the next one, vi keys with letters for commands, or a search.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_runs_as_written_however_the_desk_left_the_keys() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let size = TermSize { cols: 80, rows: 24 };
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let terminal = shell.core.terminal(machine_id, session, size, shell.phone.clone());
    let vi_keys = match shell.name.as_str() {
        "zsh" => "bindkey -v",
        "fish" => "fish_vi_key_bindings",
        _ => "set -o vi",
    };
    let mut expected = Vec::new();
    for (keys, name) in [("true", "usual"), (vi_keys, "vi")] {
        shell.run(keys).await;
        expected.push(keys.to_owned());
        // A lone Esc, a vi command that waits for a letter, and an open search of the history.
        for (at, left) in ["echo half\x1b", "echo half\x1br", "\x12ech"].into_iter().enumerate() {
            terminal.type_in(left.into());
            tokio::time::sleep(Duration::from_secs(1)).await;
            let said = format!("{name}-{at}");
            let line = format!("echo {said}");
            assert_eq!(shell.run(&line).await.output.trim(), said);
            expected.push(line);
        }
    }
    if shell.name != "bash" {
        // Two lines stay one, also in fish, which takes no paste while it works on the key. bash
        // before 5.1 never does.
        let lines = "echo first\necho second";
        assert!(shell.run(lines).await.output.trim().ends_with("second"));
        expected.push(lines.to_owned());
    }
    let ran = shell.items().into_iter().map(|item| match item.what {
        What::Ran { title, .. } => title,
        other => panic!("{other:?}"),
    });
    assert_eq!(ran.collect::<Vec<_>>(), expected);
}

/// What stands half-typed at the prompt makes way for a line from the phone. With key bindings of
/// somebody else's it never does, and then a line is typed only where nothing stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_is_not_joined_to_what_somebody_types_in_a_phones_terminal() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let work = machine.home.join("work");
    let size = TermSize { cols: 80, rows: 24 };
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let terminal = shell.core.terminal(machine_id, session, size, shell.phone.clone());
    let row = |line: &str| {
        shell.items().into_iter().find_map(|item| match item.what {
            What::Said { text, queued, held, .. } if text == line => Some((queued, held)),
            _ => None,
        })
    };
    let waits = async |line: &str| {
        shell.say(line, Vec::new());
        wait("it waits", || row(line).filter(|(queued, _)| *queued)).await;
    };

    // A key for the command that runs holds nothing.
    shell.start_program("sleep 2").await;
    waits("touch after").await;
    terminal.type_in(b"x".to_vec());
    wait("the line that waited", || work.join("after").exists().then_some(())).await;
    shell.back().await;

    // Letters all the time, so that one comes just as a line is about to go in.
    for round in 0..3 {
        let line = format!("touch joined-{round}");
        shell.start_program("sleep 1").await;
        waits(&line).await;
        let done = || row(&line).is_some_and(|(_, held)| held) || work.join(&line[6..]).exists();
        for _ in 0..20 {
            terminal.type_in(b"x".to_vec());
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        wait("held or run", || done().then_some(())).await;
        // Ctrl+U: an empty line again.
        terminal.type_in(b"\x15".to_vec());
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    // Before a prompt that takes its time, once the line is on its way.
    if shell.name != "fish" {
        shell.run(r#"[ -z "$ZSH_VERSION" ] || setopt promptsubst; PS1='$(sleep 6)$ '"#).await;
        waits("touch early").await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        terminal.type_in(b"echo mine ".to_vec());
        wait("held", || row("touch early").filter(|(_, held)| *held)).await;
        shell.prompt().await;
        assert!(!work.join("early").exists(), "it ran");
    }
    let joined = |item: &Item| {
        matches!(&item.what, What::Ran { title, .. }
            if title.contains("touch") && !title.starts_with("touch"))
    };
    assert!(!shell.items().iter().any(joined), "{:?}", shell.items());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_line_is_not_typed_behind_what_stands_at_the_prompt() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let size = TermSize { cols: 80, rows: 24 };
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let terminal = shell.core.terminal(machine_id, session, size, shell.phone.clone());
    // As it should be: what stands there makes way, and comes back. Before its first prompt, no
    // shell can tell.
    shell.run("echo zero").await;
    shell.half_typed(&terminal, "echo half-a").await;
    // The second one is on its way before the first one runs, and waits for the next prompt.
    shell.say("echo between", Vec::new());
    shell.say("echo behind", Vec::new());
    assert_eq!(shell.done("echo between").await.output.trim(), "between");
    assert_eq!(shell.done("echo behind").await.output.trim(), "behind");
    shell.stands_again("half-a", "behind").await;
    terminal.type_in(b"-line\r".to_vec());
    assert_eq!(shell.done("echo half-a-line").await.output.trim(), "half-a-line");
    shell.back().await;

    let refuses = async |line: &str| {
        *shell.phone.refused.lock().unwrap() = Some(Vec::new());
        shell.say(line, Vec::new());
        let refusal = || shell.phone.refused.lock().unwrap().as_ref()?.first().cloned();
        let (said, why) = wait("the refusal", refusal).await;
        assert!(why.contains("Something is typed at the prompt already"), "{why}");
        talk.cancel(said);
        let gone = || (*shell.phone.failed.lock().unwrap() == 0).then_some(());
        wait("the refusal to go", gone).await;
        *shell.phone.refused.lock().unwrap() = None;
    };
    if shell.name == "bash" {
        // Where a line goes on, bash can't put its start aside, and what stands there stays. The
        // same behind a key that runs a function, after which bash 3.2 shows the usual prompt there.
        for (key, word) in [("", "goes"), ("\x1b[0n", "runs")] {
            terminal.type_in(format!("{key}echo {word} \\\r").into_bytes());
            tokio::time::sleep(Duration::from_secs(1)).await;
            terminal.type_in(b"o".to_vec());
            refuses("echo second").await;
            terminal.type_in(b"n\r".to_vec());
            let done = shell.done(&format!("echo {word} on")).await;
            assert_eq!(done.output.trim(), format!("{word} on"));
            shell.back().await;
        }
    }
    if shell.name != "fish" {
        // A line that comes before a slow prompt is there waits for it.
        shell.run(r#"[ -z "$ZSH_VERSION" ] || setopt promptsubst; PS1='$(sleep 5)$ '"#).await;
        assert_eq!(shell.run("echo early").await.output.trim(), "early");
        shell.run("PS1='$ '").await;
    }

    if shell.name == "zsh" {
        // What comes behind a loop that the shell runs itself isn't added to the desk's line.
        shell.half_typed(&terminal, "echo desk-").await;
        shell.say("t=$((SECONDS+3)); while [ $SECONDS -lt $t ]; do :; done", Vec::new());
        let works = || matches!(shell.now().state, SessionState::Working { .. }).then_some(());
        wait("the loop runs", works).await;
        shell.say("echo phone", Vec::new());
        assert_eq!(shell.done("echo phone").await.output.trim(), "phone");
        shell.stands_again("desk-", "phone").await;
        terminal.type_in(b"line\r".to_vec());
        assert_eq!(shell.done("echo desk-line").await.output.trim(), "desk-line");
        shell.back().await;
    }

    // Nor does it come back in the middle of a line that goes on.
    shell.half_typed(&terminal, "echo half-a").await;
    shell.say("echo in''side &&", Vec::new());
    tokio::time::sleep(Duration::from_millis(300)).await;
    shell.say("true", Vec::new());
    wait("inside", || {
        let inside = |item: Item| match item.what {
            What::Ran { output, .. } => (plain(&output).trim() == "inside").then_some(()),
            _ => None,
        };
        shell.items().into_iter().find_map(inside)
    })
    .await;
    shell.stands_again("half-a", "inside").await;
    terminal.type_in(b"-word\r".to_vec());
    assert_eq!(shell.done("echo half-a-word").await.output.trim(), "half-a-word");
    shell.back().await;

    if shell.name != "zsh" {
        // What the desk types on while the phone's command runs comes behind what it had typed before.
        shell.half_typed(&terminal, "echo dé").await;
        shell.begin("sleep 2").await;
        terminal.type_in(b"sk".to_vec());
        shell.done("sleep 2").await;
        shell.stands_again("dé", "sleep").await;
        terminal.type_in(b" end\r".to_vec());
        assert_eq!(shell.done("echo désk end").await.output.trim(), "désk end");
        shell.back().await;
    }
    if shell.name == "zsh" {
        // A value that the phone has the shell edit isn't the desk's line.
        shell.run("x=value").await;
        shell.half_typed(&terminal, "echo half-").await;
        shell.say("vared x", Vec::new());
        tokio::time::sleep(Duration::from_secs(2)).await;
        terminal.type_in(b"2\r".to_vec());
        shell.done("vared x").await;
        shell.stands_again("half-", "vared").await;
        terminal.type_in(b"desk\r".to_vec());
        assert_eq!(shell.done("echo half-desk").await.output.trim(), "half-desk");
        shell.back().await;
        assert_eq!(shell.run("echo $x").await.output.trim(), "value2");
    }

    // What waits behind a message of two lines runs after both, also in a shell that takes them one
    // by one.
    shell.begin("sleep 2").await;
    shell.say("echo o''ne\necho t''wo", Vec::new());
    shell.say("echo three", Vec::new());
    assert_eq!(shell.done("echo three").await.output.trim(), "three");
    shell.back().await;

    shell.run(shell.deaf()).await;
    assert_eq!(shell.run("echo first").await.output.trim(), "first");

    // Also with the cursor back at its start.
    terminal.type_in(b"echo rest-of\x01".to_vec());
    tokio::time::sleep(Duration::from_secs(1)).await;
    refuses("echo second").await;
    // What stands there is as it was, for the desk to go on with.
    terminal.type_in(b"\x05-the-desk\r".to_vec());
    assert_eq!(shell.done("echo rest-of-the-desk").await.output.trim(), "rest-of-the-desk");
    shell.back().await;
    assert_eq!(shell.run("echo third").await.output.trim(), "third");
    if shell.name != "zsh" {
        return;
    }

    // A line that waited for the prompt keeps its row, for the person to send again.
    let row = || {
        shell.items().into_iter().rev().find_map(|item| match item.what {
            What::Said { text, queued, held, .. } if text == "echo waited" => {
                Some((item.id, queued, held))
            }
            _ => None,
        })
    };
    shell.say("sleep 7; print -z echo of-its-own", Vec::new());
    wait("sleep runs", || matches!(shell.now().state, SessionState::Working { .. }).then_some(()))
        .await;
    shell.say("echo waited", Vec::new());
    wait("it waits", || row().filter(|row| row.1 && !row.2)).await;
    let (id, ..) = wait("it is held", || row().filter(|row| row.2)).await;
    terminal.type_in(b"\r".to_vec());
    assert_eq!(shell.done("echo of-its-own").await.output.trim(), "of-its-own");
    shell.back().await;
    shell.row("held/send", &id).await;
    assert_eq!(shell.done("echo waited").await.output.trim(), "waited");
}

/// zsh asks about a misspelled word before it tells of a command. A line from the phone isn't asked
/// about, as the next one would be the answer, and what is asked at the desk is said on the phone.
#[tokio::test(flavor = "multi_thread")]
async fn zsh_asks_about_spelling_only_at_the_desk() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    if shell.name != "zsh" {
        return;
    }
    shell.run("setopt correct").await;
    assert_eq!(shell.run("ecoh one").await.exit, Some(127));
    assert_eq!(shell.run("echo two").await.output.trim(), "two");
    let kept = shell.run("setopt | grep correct; unsetopt correct").await;
    assert_eq!(kept.output.trim(), "correct");
    // What the line itself sets stays.
    assert_eq!(shell.run("setopt | grep -c correct").await.output.trim(), "0");
    shell.run("setopt correct_all").await;

    let size = TermSize { cols: 80, rows: 24 };
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let terminal = shell.core.terminal(machine_id, session, size, shell.phone.clone());
    terminal.type_in(b"ecoh three\r".to_vec());
    let card = shell.carded("zsh: correct 'ecoh' to 'echo' [nyae]?").await;
    assert_eq!(card.keys, ["y", "n", "enter"]);
    let asked = shell.now().front;
    shell.tap(&card, "y").await;
    assert_eq!(shell.done("echo three").await.output.trim(), "three");
    // Another answer to that comes only now.
    let why = shell.refused(&talk, asked, "y", Vec::new()).await;
    assert!(why.starts_with("The program changed"), "{why}");
}

/// What a person's own .bashrc sets, on Debian and Ubuntu also what theirs comes with.
#[tokio::test(flavor = "multi_thread")]
async fn bash_with_settings_of_its_own() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let start_file = machine.home.join(".bashrc");
    let mut lines = std::fs::read_to_string(&start_file).unwrap();
    lines.push_str("HISTCONTROL=ignoreboth\nPROMPT_COMMAND='history -a 2>/dev/null'\n");
    std::fs::write(&start_file, lines).unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    if shell.name != "bash" {
        return;
    }

    // A line that is kept out of the history doesn't get the name of the one before it, and one
    // that runs again keeps its own.
    shell.run("echo same").await;
    shell.say(" echo hidden", Vec::new());
    assert_eq!(shell.done("Command").await.output.trim(), "hidden");
    shell.back().await;
    let count = |name: &str| {
        let named = |item: &Item| matches!(&item.what, What::Ran { title, .. } if title == name);
        shell.items().iter().filter(|item| named(item)).count()
    };
    for times in 2..4 {
        shell.say("echo same", Vec::new());
        wait("the same line again", || (count("echo same") == times).then_some(())).await;
        shell.done("echo same").await;
        shell.back().await;
    }
    assert_eq!(count("Command"), 1);

    // Read again, the start file sets PROMPT_COMMAND without what kr had added.
    shell.run("source ~/.bashrc").await;
    let done = shell.run("sh -c 'exit 3'").await;
    assert_eq!((done.state, done.exit), (RunState::Failed, Some(3)));
    shell.prompt().await;

    // A language that the computer doesn't have: bash says so once, and not for each mark.
    let size = TermSize { cols: 80, rows: 24 };
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let _terminal = shell.core.terminal(machine_id, session, size, shell.phone.clone());
    // Everything up to what this line prints.
    let drawn = async |line: &str, prints: &'static str| {
        shell.run(line).await;
        let phone = &shell.phone;
        wait(prints, || {
            let mut drawn = phone.drawn.lock().unwrap();
            let text = String::from_utf8_lossy(&drawn).into_owned();
            text.contains(prints).then(|| drawn.clear())?;
            Some(text)
        })
        .await
    };
    shell.run("export LC_ALL=xx_XX.UTF-8").await;
    // The terminal may be drawn anew at any time, with all that was said before.
    shell.run("clear").await;
    drawn(r#"echo lo""ud"#, "loud").await;
    shell.run("cd /").await;
    let marked = drawn(r#"echo qui""et"#, "quiet").await;
    assert!(!marked.contains("setlocale"), "{marked}");
}

/// What a start file sets behind our lines: a text of its own in front of each command's output, which
/// ends in a backslash, and one at each prompt, as on Fedora. Or both in the place of ours, as in
/// GNOME's terminal on Red Hat's systems.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_file_that_marks_commands_itself() {
    let beside = r"
PROMPT_COMMAND+=('')
at_prompt() { printf '\033]3008;end=1\033\\'; }
PROMPT_COMMAND+=(at_prompt)
PS0='\033]3008;start=1;cwd=$PWD\033\\'${PS0:-}";
    let instead = r#"
at_prompt() { printf '\033]0;a title\033\\\033]7;file://%s%s\033\\' "$HOSTNAME" "$PWD"; }
PROMPT_COMMAND="at_prompt"
PS0=$(printf '\033]777;preexec\033\\')"#;
    for marks in [beside, instead] {
        let mut machine = Machine::start();
        start_with(&machine.home, marks, "", "");
        // This computer may have such a file itself.
        let start_file = machine.home.join(".bashrc");
        let lines = std::fs::read_to_string(&start_file).unwrap();
        std::fs::write(&start_file, format!("PS0=\n{lines}")).unwrap();
        let (shell, _talk, _watch) = start(&mut machine).await;
        shell.prompt().await;
        assert_eq!(shell.run("echo one").await.output.trim(), "one");
        shell.prompt().await;
        shell.run("cd /usr/lib").await;
        wait("the new folder", || shell.now().folder.ends_with("/usr/lib").then_some(())).await;
        shell.prompt().await;
        let failed = shell.run("sh -c 'exit 3'").await;
        assert_eq!((failed.state, failed.exit), (RunState::Failed, Some(3)));
    }
}

/// A prompt without our lines that reads like a question gets the program all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_prompt_with_a_choice_in_it_is_no_question() {
    let mut machine = Machine::start();
    std::fs::create_dir_all(machine.home.join(".config/fish")).unwrap();
    let fish = "function fish_prompt; printf '[dev/main] $ '; end\n";
    for (file, prompt) in [
        (".zshrc", "PROMPT='[dev/main] $ '\n"),
        (".bashrc", "PS1='[dev/main] $ '\n"),
        (".bash_profile", "PS1='[dev/main] $ '\n"),
        (".config/fish/config.fish", fish),
    ] {
        std::fs::write(machine.home.join(file), prompt).unwrap();
    }
    let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    shell.shows(">>>").await;
    assert!(shell.card().is_none());
}

/// `opencode run` and `opencode auth login` don't open OpenCode's screen: what they print is in the
/// conversation, and they take a line.
#[tokio::test(flavor = "multi_thread")]
async fn a_command_of_opencode_is_used_like_any_other() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let program = machine.home.join("work/opencode");
    std::fs::create_dir_all(machine.home.join("work")).unwrap();
    let script = r#"#!/usr/bin/env python3
import sys, time
if sys.argv[1] == "run":
    print("Mostly blue", flush=True)
    time.sleep(2)
else:
    print("Connected with", input("API key: "))
"#;
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let done = shell.run("./opencode run 'Which colour is it?'").await;
    assert!(done.output.contains("Mostly blue"), "{}", done.output);
    let line = "./opencode auth login";
    shell.start_program(line).await;
    wait("the question", || {
        let asks = |what| matches!(what, What::Ran { output, .. } if output.contains("API key:"));
        shell.items().into_iter().any(|item| asks(item.what)).then_some(())
    })
    .await;
    shell.say("key-42", Vec::new());
    let done = shell.done(line).await;
    assert!(done.output.contains("Connected with key-42"), "{}", done.output);
}

/// No module says what this agent does, so its command keeps what it printed.
#[tokio::test(flavor = "multi_thread")]
async fn a_coding_agent_without_a_module_leaves_what_it_said() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let program = machine.home.join("work/aider");
    std::fs::create_dir_all(machine.home.join("work")).unwrap();
    // It draws its own line to type in, and then runs longer than a command that ends at once.
    let script = "#!/usr/bin/env python3\nimport time\nprint('\\x1b[?2004hMostly blue', flush=True)\n\
                  time.sleep(6)\nprint('\\x1b[?2004lBye')\n";
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::os::unix::fs::PermissionsExt::from_mode(0o755))
        .unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let done = shell.run("./aider").await;
    assert!(done.output.contains("Mostly blue") && done.output.contains("Bye"), "{done:?}");
}

/// oh-my-zsh asks every 13 days whether to update, and `ssh-add` in a start file asks for a
/// passphrase. What the phone starts is typed at the prompt, and answers neither.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_waits_for_what_the_start_file_asks() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    // One is asked by the shell itself and one by a program.
    let key = "bash -c 'read -rsp \"Passphrase for the key: \" key; \
               printf %s \"$key\" > ~/passphrase; echo'\n";
    let asks = "printf 'Would you like to update? [Y/n] '\nread -r update\n\
                printf %s \"$update\" > ~/update\nbash ~/upgrade.sh\n";
    let fish = "read -P 'Would you like to update? [Y/n] ' update\n\
                printf %s $update > ~/update\nbash ~/upgrade.sh\n";
    // The update is quiet for a while, and then for a while on a screen of its own.
    let upgrade = "echo updating\nsleep 3\nprintf '\\033[?1049h'\nsleep 3\n\
                   printf '\\033[?1049l'\nread -rt 1 stray\nprintf %s \"$stray\" > ~/stray\n";
    std::fs::write(machine.home.join("upgrade.sh"), upgrade).unwrap();
    for (file, asks) in [(".zshrc", asks), (".bashrc", asks), (".config/fish/config.fish", fish)] {
        let file = machine.home.join(file);
        let rest = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, asks.to_owned() + key + &rest).unwrap();
    }
    let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    let card = shell.carded("Would you like to update? [Y/n]").await;
    // Long enough for the program to be typed, and for the advice to a shell without our lines.
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(!shell.screen().contains("doesn't tell"), "{}", shell.screen());
    shell.tap(&card, "y").await;
    // fish reads this with its line editor, where a key is not yet an answer.
    if shell.name == "fish" {
        tokio::time::sleep(Duration::from_secs(3)).await;
        shell.press("enter");
    }
    let question = wait("the passphrase", || shell.now().password).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    shell.password(question, "correct horse").await.expect("sent");
    shell.open("python3").await;
    let read = |name| std::fs::read_to_string(machine.home.join(name)).unwrap();
    let answers = [read("update"), read("stray"), read("passphrase")];
    assert_eq!(answers, ["y", "", "correct horse"]);
}

/// The start file asks for a password as it goes on, which fish reads as it reads its prompt. What
/// the session is started with is no answer, and starts by itself behind it.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_starts_behind_a_password_of_the_start_file() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let asks = "Password for the key: ";
    let sh = format!(
        "echo hello; sleep 1.2; printf '{asks}'; stty -echo; read told; stty echo\n\
         echo \"$told\" >~/told; echo; sleep 0.5\n"
    );
    let fish =
        format!("echo hello; sleep 1.2; read -s -P '{asks}' told; echo $told >~/told; sleep 0.5\n");
    for (file, asks) in [(".zshrc", &sh), (".bashrc", &sh), (".config/fish/config.fish", &fish)] {
        let file = machine.home.join(file);
        let rest = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, asks.to_owned() + &rest).unwrap();
    }
    let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    shell.shows(asks.trim_end()).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let told = || std::fs::read_to_string(machine.home.join("told")).unwrap_or_default();
    assert_eq!(told(), "");
    let terminal = shell.terminal();
    terminal.type_in(b"open sesame\r".to_vec());
    wait("the answer", || (!told().is_empty()).then_some(())).await;
    assert_eq!(told(), "open sesame\n");
    shell.shows(">>>").await;
}

/// The start file ends in another shell, which has our lines too and tells of its own prompts.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_starts_in_a_shell_that_the_start_file_ends_in() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    for (file, lines) in [
        (".zshrc", "fish\n"),
        (".bashrc", "[ -n \"$INNER\" ] || fish\n"),
        (".config/fish/config.fish", "if string match -q '*fish' $SHELL; INNER=1 bash; end\n"),
    ] {
        let file = machine.home.join(file);
        let rest = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, rest + lines).unwrap();
    }
    let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    shell.shows(">>>").await;
    // So does what a phone sends before the first prompt, and what it sends later.
    let (shell, _talk, _watch) = start_app(&mut machine, None).await;
    for file in ["first", "second"] {
        shell.say(&format!("touch {file}"), Vec::new());
        let file = machine.home.join("work").join(file);
        wait("the file", || file.exists().then_some(())).await;
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Some themes draw the prompt in a way that keeps our lines from telling of it. What the session is
/// started with starts all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_starts_at_a_prompt_that_nothing_tells_of() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    for (file, more) in [
        (".zshrc", "precmd_functions=()\n"),
        (".bashrc", "PROMPT_COMMAND=true\ntrap true DEBUG\n"),
        (
            ".config/fish/config.fish",
            "functions -e (functions -a | string match '__kr_*')\nfunction fish_prompt; echo 'me> '; end\n",
        ),
    ] {
        let file = machine.home.join(file);
        let rest = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, rest + more).unwrap();
    }
    let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    shell.shows(">>>").await;
}

/// A start file hangs. Whoever stops it doesn't mean what the phone starts there to run then: neither
/// while that waits, nor once it is typed and nothing has read it, nor where the Stop is for a
/// program that has just ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_waits_does_not_start_after_a_stop() {
    for (after, late) in [(0, false), (8, false), (0, true)] {
        let mut machine = Machine::start();
        std::fs::create_dir_all(machine.home.join(".config/fish")).unwrap();
        for file in [".zshrc", ".bashrc", ".bash_profile", ".config/fish/config.fish"] {
            std::fs::write(machine.home.join(file), "echo begun\nsleep 60\n").unwrap();
        }
        let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
        shell.shows("begun").await;
        tokio::time::sleep(Duration::from_secs(after)).await;
        let held = || wait("held", || shell.waits("python3").filter(|row| row.2));
        if late {
            let (machine, session) = (shell.machine.clone(), shell.session.clone());
            let another = shell.now().front + 1;
            shell.core.press(machine, session, another, vec!["ctrl+c".into()]);
            held().await;
        }
        shell.press("ctrl+c");
        let (line, ..) = held().await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!shell.screen().contains(">>>"), "{}", shell.screen());
        shell.row("held/send", &line).await;
        shell.shows(">>>").await;
    }
}

/// Prints and reads nothing, as a build does.
const TICKS: &str = r#"
import time
try:
    for number in range(1000):
        print("tick", number, flush=True)
        time.sleep(0.2)
except KeyboardInterrupt:
    print("stopped")
"#;

/// Keys for a program that reads nothing wait for seconds, one after the other. Stop doesn't wait
/// behind them.
#[tokio::test(flavor = "multi_thread")]
async fn stop_overtakes_keys_that_nothing_reads() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    std::fs::write(machine.home.join("work/ticks.py"), TICKS).unwrap();
    // As the apps' Stop button does it, and as Ctrl+C in the row of keys.
    for (line, button) in [("python3 ticks.py", true), ("python3 -u ticks.py", false)] {
        shell.start_program(line).await;
        // Python can be slow to start, and a Stop before the script runs ends it without a word.
        wait("the first tick", || {
            shell.items().into_iter().find_map(|item| match item.what {
                What::Ran { title, output, .. } if title == line => {
                    output.contains("tick").then_some(())
                }
                _ => None,
            })
        })
        .await;
        for key in ["enter", "y", "enter"] {
            shell.press(key);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let asked = Instant::now();
        match button {
            true => {
                let (machine, session) = (shell.machine.clone(), shell.session.clone());
                let front = shell.now().front;
                let stop = shell.core.run(machine, session, front, "shell/stop".into(), None);
                stop.await.expect("stopped");
            }
            false => shell.press("ctrl+c"),
        }
        let done = shell.done(line).await;
        assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
        assert!(done.output.contains("stopped"), "{}", done.output);
        shell.back().await;
    }
    // None of the keys is left for the prompt.
    assert_eq!(shell.run("echo after").await.output.trim_end(), "after");
    shell.over("echo after").await;

    // Nor does a line run that Stop held, and whose Send button was tapped before the next Stop.
    let row = |waits: fn(bool) -> bool| {
        shell.items().into_iter().find_map(|item| match item.what {
            What::Said { text, held, .. } if text == "touch held" && waits(held) => Some(item.id),
            _ => None,
        })
    };
    shell.start_program("python3 ./ticks.py").await;
    shell.say("touch held", Vec::new());
    wait("it waits", || row(|held| !held)).await;
    shell.press("ctrl+c");
    let id = wait("held", || row(|held| held)).await;
    shell.over("python3 ./ticks.py").await;
    shell.start_program("python3 ticks.py x").await;
    shell.press("enter");
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let front = shell.now().front;
    let send = shell.core.run(machine_id, session, front, "held/send".into(), Some(id));
    let stop = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        shell.press("ctrl+c");
    };
    let (sent, ()) = tokio::join!(send, stop);
    assert!(sent.is_err(), "sent after the Stop");
    shell.over("python3 ticks.py x").await;
    assert!(row(|held| held).is_some());
    assert!(!machine.home.join("work/held").exists());
}

/// Messages to a Python prompt that is still busy with the last one. Python goes on after the
/// Stop, and then those must not run.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_sent_before_a_stop_does_not_run_after_it() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("python3").await;
    shell.shows(">>>").await;
    shell.say("while True: pass\n", Vec::new());
    shell.shows("while True: pass").await;
    tokio::time::sleep(Duration::from_secs(1)).await;

    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("open('late', 'w')", Vec::new());
    shell.press("enter");
    shell.say("open('later', 'w')", Vec::new());
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = Instant::now();
    shell.press("ctrl+c");
    shell.shows("KeyboardInterrupt").await;
    // A program that reads nothing has 5 s to, and the Stop doesn't wait for that.
    assert!(asked.elapsed() < Duration::from_secs(4), "{:?}", asked.elapsed());
    tokio::time::sleep(Duration::from_millis(700)).await;
    let said = plain(&shell.shows(">>>").await.rows.join("\n"));
    assert_eq!((said.matches("KeyboardInterrupt").count(), said.contains("57990")), (1, false));
    // The person is told, and what comes after the Stop goes in.
    let refused = || {
        let all = shell.phone.refused.lock().unwrap().clone().unwrap_or_default();
        all.into_iter().map(|(id, _)| id).collect::<std::collections::BTreeSet<_>>().len()
    };
    wait("both refusals", || (refused() == 2).then_some(())).await;
    shell.say("print('n' + 'ext')", Vec::new());
    shell.shows("next").await;
    let work = machine.home.join("work");
    assert!(!work.join("late").exists() && !work.join("later").exists());
}

impl Shell {
    /// The row of a line that waited: its id, and whether it still waits and is held.
    fn waits(&self, text: &str) -> Option<(String, bool, bool)> {
        self.items().into_iter().rev().find_map(|item| match item.what {
            What::Said { text: found, queued, held, .. } if found == text => {
                Some((item.id, queued, held))
            }
            _ => None,
        })
    }

    /// The line that has the shell do nothing on the key with which kr puts aside what stands at
    /// the prompt.
    fn deaf(&self) -> &'static str {
        match self.name.as_str() {
            "zsh" => r"nothing() { :; }; zle -N nothing; bindkey -M emacs '\e[57999u' nothing",
            "fish" => r"bind \e\[57999u true",
            _ => r#"bind -x '"\e[57999u": true'"#,
        }
    }

    /// Says a line and waits until its command runs, or already asks something: a busy phone hears
    /// only the last of two states.
    async fn begin(&self, line: &str) {
        self.say(line, Vec::new());
        wait(&format!("{line} runs"), || self.works(line).or_else(|| self.open_already(line)))
            .await;
    }

    fn open_already(&self, line: &str) -> Option<()> {
        let asks = matches!(self.now().state, SessionState::NeedsYou { .. });
        let open = self.items().into_iter().rev().find_map(|item| match item.what {
            What::Ran { title, state, .. } if title == line => Some(state == RunState::Open),
            _ => None,
        });
        (asks && open == Some(true)).then_some(())
    }

    fn works(&self, line: &str) -> Option<()> {
        let now = self.now();
        let start = &line[..line.len().min(20)];
        let says = now.title.starts_with(start) || now.line.starts_with(start);
        (matches!(now.state, SessionState::Working { .. }) && says).then_some(())
    }

    fn terminal(&self) -> Arc<RemoteTerminal> {
        let size = TermSize { cols: 80, rows: 24 };
        let (machine, session) = (self.machine.clone(), self.session.clone());
        self.core.terminal(machine, session, size, self.phone.clone())
    }

    /// Types the start of a line at the desk and waits until its last word stands there.
    async fn half_typed(&self, terminal: &RemoteTerminal, half: &str) {
        self.phone.drawn.lock().unwrap().clear();
        terminal.type_in(half.as_bytes().to_vec());
        let word = half.split_whitespace().next_back().unwrap();
        wait(half, || {
            let drawn = String::from_utf8_lossy(&self.phone.drawn.lock().unwrap()).into_owned();
            drawn.contains(word).then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The first line of a message may start a program that reads. The second is a command as well, and
/// nothing for that program.
#[tokio::test(flavor = "multi_thread")]
async fn both_lines_of_a_waiting_message_go_to_the_shell() {
    both_lines(false).await;
    // A shell that was opened before an update keeps the lines that it was started with.
    both_lines(true).await;
}

async fn both_lines(before: bool) {
    let mut machine = Machine::start();
    start_files(&machine.home);
    for name in ["marks.zsh", "marks.bash", "marks.fish"].iter().filter(|_| before) {
        let file = machine.home.join(name);
        let lines = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, lines.replace(";aside=1;wipe=1", "")).unwrap();
    }
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    for at in 0..8 {
        let busy = format!("sleep 2.{at}");
        shell.begin(&busy).await;
        let (out, second) = (format!("out-{at}"), format!("second-{at}"));
        shell.say(&format!("cat > {out}\ntouch {second}"), Vec::new());
        let work = machine.home.join("work");
        wait("cat runs", || work.join(&out).exists().then_some(())).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(std::fs::read_to_string(work.join(&out)).unwrap(), "", "try {at}");
        // A key is refused while the phone hasn't heard yet which program is in front.
        let mut pressed = None::<Instant>;
        wait("the second line", || {
            if pressed.is_none_or(|at| at.elapsed() > Duration::from_secs(4)) {
                pressed = Some(Instant::now());
                shell.press("ctrl+d");
            }
            work.join(&second).exists().then_some(())
        })
        .await;
        shell.back().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Somebody has typed half a line in the terminal while a command runs. A line from the phone is
/// one of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_is_not_joined_to_half_a_line_of_the_desk() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let terminal = shell.terminal();
    let work = machine.home.join("work");

    // The shell itself is busy.
    let own = match shell.name.as_str() {
        "fish" => "set t (math (date +%s) + 4); while test (date +%s) -lt $t; end",
        _ => "t=$((SECONDS+4)); while [ $SECONDS -lt $t ]; do :; done",
    };
    shell.begin(own).await;
    shell.half_typed(&terminal, "echo rm -rf ").await;
    shell.say("echo bu''ild", Vec::new());
    assert_eq!(shell.done("echo bu''ild").await.output.trim(), "build");
    shell.over("echo bu''ild").await;
    // What was half typed is still the desk's.
    tokio::time::sleep(Duration::from_secs(1)).await;
    terminal.type_in(b"desk\r".to_vec());
    assert_eq!(shell.done("echo rm -rf desk").await.output.trim(), "rm -rf desk");
    shell.over("echo rm -rf desk").await;

    // A program reads lines.
    shell.begin("cat > got").await;
    terminal.type_in(b"rm -rf ".to_vec());
    tokio::time::sleep(Duration::from_millis(500)).await;
    shell.say("echo la''ter", Vec::new());
    wait("it waits", || shell.waits("echo la''ter").filter(|row| row.1)).await;
    terminal.type_in(b"desk\r".to_vec());
    tokio::time::sleep(Duration::from_millis(500)).await;
    terminal.type_in(b"\x04".to_vec());
    shell.done("cat > got").await;
    assert_eq!(std::fs::read_to_string(work.join("got")).unwrap(), "rm -rf desk\n");
    // It runs by itself, unless what was typed in the terminal had it held.
    shell.back().await;
    if let Some((id, _, true)) = shell.waits("echo la''ter") {
        shell.row("held/send", &id).await;
    }
    assert_eq!(shell.done("echo la''ter").await.output.trim(), "later");
    shell.over("echo la''ter").await;

    // A key that a program took by itself is no half line: the next question gets its answer.
    let line = r#"bash -c 'read -rn1 -p "Sure? " a; echo; read -p "Name: " n; echo got-$a-$n'"#;
    shell.begin(line).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    terminal.type_in(b"y".to_vec());
    shell.carded("Name:").await;
    shell.say("kala", Vec::new());
    let done = shell.done(line).await;
    assert!(done.output.contains("got-y-kala"), "{}", done.output);
}

/// A key of ours, typed after each Stop, has the shell throw away what stands at its prompt. With any
/// keys, and whatever half a line looks like.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_stop_leaves_at_the_prompt_is_thrown_away() {
    const KEY: &[u8] = b" \x1b[201~\x1b[57990u";
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let terminal = shell.terminal();
    let pause = || tokio::time::sleep(Duration::from_millis(700));
    let vi = match shell.name.as_str() {
        "zsh" => "bindkey -v",
        "fish" => "fish_vi_key_bindings",
        _ => "set -o vi",
    };
    for keys in ["", vi] {
        if !keys.is_empty() {
            shell.run(keys).await;
        }
        // The last two: in the middle of a paste, and where letters are commands.
        for (round, half) in ["echo ha", "echo \x1b[200~ha\rl", "echo ha\x1b"].iter().enumerate() {
            terminal.type_in(half.as_bytes().to_vec());
            pause().await;
            terminal.type_in(KEY.to_vec());
            pause().await;
            let next = format!("echo whole{round}{}", keys.len());
            terminal.type_in(format!("{next}\r").into_bytes());
            assert_eq!(shell.done(&next).await.output.trim(), &next[5..]);
            shell.over(&next).await;
        }
    }
}

/// Stop, while the prompt after the command takes its time. The command's card closes, and the next
/// line runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_after_a_stop_runs_behind_a_slow_prompt() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let slow = match shell.name.as_str() {
        "zsh" => {
            "slow() { sleep 1 }; precmd_functions=(slow $precmd_functions); setopt promptsubst; \
             PROMPT='$(sleep 2; echo >>~/drawn)$ '"
        }
        "fish" => "function __kr_their_prompt; sleep 3; echo >>~/drawn; echo -n '$ '; end",
        _ => "PS1='$(sleep 3; echo >>~/drawn)$ '",
    };
    let drawn = || std::fs::read(machine.home.join("drawn")).map_or(0, |lines| lines.len());
    shell.run(slow).await;
    let next = async |name: String| {
        shell.say(&format!("touch {name}"), Vec::new());
        shell.done(&format!("touch {name}")).await;
        assert!(machine.home.join("work").join(&name).exists());
        shell.back().await;
        // The mark for the end comes before a prompt that has been drawn.
        tokio::time::sleep(Duration::from_millis(3500)).await;
    };
    for round in 0..2 {
        // The shell itself is in front, so the next line goes into it.
        let line = match shell.name.as_str() {
            "fish" => format!("while true; end; : {round}"),
            // bash can miss a Ctrl-C between two commands of its own that take no time.
            "bash" => format!("sleep 30 & wait; : {round}"),
            _ => format!("while :; do :; done; : {round}"),
        };
        shell.begin(&line).await;
        let before = drawn();
        shell.say_and_stop("echo second").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        shell.say(&format!("echo behind-{round}"), Vec::new());
        shell.done(&line).await;
        shell.done(&format!("echo behind-{round}")).await;
        assert_eq!(drawn(), before + 1, "nothing ended the prompt between the two");
        shell.back().await;
        tokio::time::sleep(Duration::from_millis(3500)).await;

        // And one that comes while the prompt is made, which it ends.
        let line = format!("echo soon-{round}");
        shell.say(&line, Vec::new());
        let printed = || {
            shell.items().into_iter().find_map(|item| match item.what {
                What::Ran { title, output, .. } if title == line => {
                    output.contains("soon").then_some(())
                }
                _ => None,
            })
        };
        wait("it ran", printed).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        shell.press("ctrl+c");
        let asked = Instant::now();
        shell.done(&line).await;
        // The end of the command is known at once in most shells, and in zsh with the prompt.
        assert!(asked.elapsed() < Duration::from_millis(3500), "{:?}", asked.elapsed());
        // What comes at the same moment as the Stop would count as sent before it.
        tokio::time::sleep(Duration::from_millis(300)).await;
        next(format!("next-{round}")).await;
    }
    assert!(
        !shell.items().iter().any(|item| {
            matches!(&item.what, What::Ran { title, .. } if title == "echo second")
        })
    );
}

/// A function that cleans up on Ctrl+C gets one of them for one Stop, however long it goes on. The
/// line that is sent then waits for its end.
#[tokio::test(flavor = "multi_thread")]
async fn a_function_with_its_own_trap_gets_one_ctrl_c_for_one_stop() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let busy = "\nbusy() { trap 'echo int >>ints' INT; t=$((SECONDS+5)); \
                while [ $SECONDS -lt $t ]; do :; done; trap - INT; }\n";
    for file in [".zshrc", ".bashrc"] {
        let lines = std::fs::read_to_string(machine.home.join(file)).unwrap();
        std::fs::write(machine.home.join(file), lines + busy).unwrap();
    }
    let (shell, _talk, _watch) = start(&mut machine).await;
    if shell.name == "fish" {
        // There Ctrl+C ends a function whatever it has trapped.
        return;
    }
    shell.prompt().await;
    shell.begin("busy").await;
    shell.say_and_stop("touch second").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    shell.say("touch third", Vec::new());
    shell.done("busy").await;
    shell.done("touch third").await;
    let work = machine.home.join("work");
    assert_eq!(std::fs::read_to_string(work.join("ints")).unwrap(), "int\n");
    assert!(!work.join("second").exists(), "it was sent before the Stop");
}

/// A shell whose marks for a command are gone seems to be at its prompt while a program runs. That
/// one gets one Ctrl+C for one Stop, and no key of ours.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_gets_no_key_after_a_stop() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell
        .run(match shell.name.as_str() {
            "zsh" => "preexec_functions=()",
            "fish" => "functions -e __kr_command",
            _ => "trap - DEBUG; PS0=",
        })
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let terminal = shell.terminal();
    terminal.type_in(b"python3 -c 'import sys, tty; tty.setraw(0); print(\"up\"); print(repr(sys.stdin.read(3)))'\r".to_vec());
    let drawn = || String::from_utf8_lossy(&shell.phone.drawn.lock().unwrap()).into_owned();
    wait("python reads", || drawn().contains("\nup").then_some(())).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    terminal.type_in(b"\x03".to_vec());
    tokio::time::sleep(Duration::from_secs(3)).await;
    terminal.type_in(b"ab".to_vec());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(drawn().contains(r"'\x03ab'"), "{:?}", drawn());
}

/// Half a line stands at the desk's prompt and makes way for a command from the phone. A Stop of that
/// leaves it.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_leaves_the_half_line_of_the_desk() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo first").await;
    let terminal = shell.terminal();
    shell.half_typed(&terminal, "echo desk-half").await;
    let line = match shell.name.as_str() {
        "fish" => "while true; end",
        // bash can miss a Ctrl-C between two commands of its own that take no time.
        "bash" => "sleep 30 & wait",
        _ => "while true; do true; done",
    };
    shell.begin(line).await;
    shell.say_and_stop("touch second").await;
    shell.done(line).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    terminal.type_in(b"-end\r".to_vec());
    assert_eq!(shell.done("echo desk-half-end").await.output.trim(), "desk-half-end");
}

/// bash 3.2 goes on counting a function that a Ctrl+C has ended, as if all that comes next were in
/// it. What runs next has its start, its end and its folder all the same.
#[tokio::test(flavor = "multi_thread")]
async fn what_runs_after_a_stopped_function_is_followed() {
    let mut machine = Machine::start();
    let busy = "busy() { while :; do :; done; }";
    start_with(&machine.home, busy, busy, "function busy; while true; end; end");
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    for (round, key) in [("one", true), ("two", false)] {
        let line = format!("busy {round}");
        shell.begin(&line).await;
        let running = || {
            let runs = |what| {
                matches!(what, What::Ran { title, state, .. }
                    if title == line && matches!(state, RunState::Running | RunState::Open))
            };
            shell.items().into_iter().any(|item| runs(item.what))
        };
        // bash can miss a Ctrl-C between two commands of its own that take no time.
        for _ in 0..10 {
            if !running() {
                break;
            }
            let (machine, session) = (shell.machine.clone(), shell.session.clone());
            let front = shell.now().front;
            match key {
                true => shell.press("ctrl+c"),
                false => {
                    let _ =
                        shell.core.run(machine, session, front, "shell/stop".into(), None).await;
                }
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        assert!(!running(), "{line} still runs");
        shell.back().await;
        let after = format!("echo after-{round}");
        assert_eq!(shell.run(&after).await.output.trim(), format!("after-{round}"));
        let failed = shell.run(&format!("sh -c 'exit 3' {round}")).await;
        assert_eq!((failed.state, failed.exit), (RunState::Failed, Some(3)));
        for (folder, ends) in [("/usr/lib", "/usr/lib"), ("~/work", "/work")] {
            shell.run(&format!("cd {folder}")).await;
            wait("the folder", || shell.now().folder.ends_with(ends).then_some(())).await;
        }
    }
}

/// The shell waits for the rest of a line. Stop on its card drops the line, and what waited behind
/// it can still be sent.
#[tokio::test(flavor = "multi_thread")]
async fn what_waits_behind_an_unfinished_line_is_sent_after_its_stop() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.begin("sleep 4").await;
    shell.say("echo 'open", Vec::new());
    shell.say("echo beh''ind", Vec::new());
    let card = shell.carded("Not run yet: the shell waits for more").await;
    shell.tap(&card, "ctrl+c").await;
    let (id, ..) = wait("held", || shell.waits("echo beh''ind").filter(|row| row.2)).await;
    shell.row("held/send", &id).await;
    assert_eq!(shell.done("echo beh''ind").await.output.trim(), "behind");
    shell.over("echo beh''ind").await;
    assert_eq!(shell.run("echo fresh").await.output.trim(), "fresh");
}

/// A session starts where its first prompt takes long, as in a very large repository. What is sent
/// before that is there runs then, in its order.
#[tokio::test(flavor = "multi_thread")]
async fn lines_wait_for_a_first_prompt_that_is_slow() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let slow = "[ -e ~/drawn ] || { sleep 5; : >~/drawn; }";
    let fish = "function fish_prompt; test -e ~/drawn; or begin; sleep 5; touch ~/drawn; end; \
                printf '$ '; end\n";
    for (file, prompt) in [
        (".zshrc", format!("setopt promptsubst; PROMPT='$({slow})$ '\n")),
        (".bashrc", format!("PS1='$({slow})$ '\n")),
        (".config/fish/config.fish", fish.to_owned()),
    ] {
        let file = machine.home.join(file);
        let before = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, before + &prompt).unwrap();
    }
    let project = machine.home.join("work/project");
    std::fs::create_dir_all(&project).unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    shell.say("cd project", Vec::new());
    shell.say("touch built", Vec::new());
    shell.done("touch built").await;
    assert!(project.join("built").exists());
}

/// The start file runs programs in front, as many of them do with plugins, and what is sent to the
/// new session at once is for the shell and not for those.
#[tokio::test(flavor = "multi_thread")]
async fn lines_wait_for_the_end_of_the_start_file() {
    for first in ["line", "button", "app"] {
        let mut machine = Machine::start();
        start_files(&machine.home);
        for file in [".zshrc", ".bashrc", ".config/fish/config.fish"] {
            let file = machine.home.join(file);
            let ours = std::fs::read_to_string(&file).unwrap();
            // Quiet for longer than a shell without our lines at its prompt.
            let runs = "touch ~/begun\nsleep 0.7\nsleep 0.6\necho starts\nsleep 2\n";
            std::fs::write(&file, ours + runs).unwrap();
        }
        let project = machine.home.join("work/project");
        std::fs::create_dir_all(&project).unwrap();
        let app = (first == "app").then_some("python");
        let (shell, _talk, _watch) = start_app(&mut machine, app).await;
        let begun = machine.home.join("begun");
        wait("the start file", || begun.exists().then_some(())).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        match first {
            "line" => {
                shell.say("cd project", Vec::new());
                shell.say("touch built", Vec::new());
                shell.done("touch built").await;
                assert!(project.join("built").exists());
            }
            "button" => {
                let front = shell.now().front;
                let (machine, session) = (shell.machine.clone(), shell.session.clone());
                let tap = shell.core.run(machine, session, front, "start/python".into(), None);
                tap.await.expect("tapped");
                shell.open("python3").await;
            }
            _ => shell.open("python3").await,
        }
    }
}

/// The start file asks something after a while. What was sent before that is no answer to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_is_no_answer_to_what_the_start_file_asks_later() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let asks = "sleep 1\nprintf 'Would you like to update? [Y/n] '\nread -r update\n\
                printf %s \"$update\" > ~/update\nsleep 1\n";
    let fish = "sleep 1\nread -P 'Would you like to update? [Y/n] ' update\n\
                printf %s $update > ~/update\nsleep 1\n";
    for (file, asks) in [(".zshrc", asks), (".bashrc", asks), (".config/fish/config.fish", fish)] {
        let file = machine.home.join(file);
        let ours = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, asks.to_owned() + &ours).unwrap();
    }
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.say("echo fi''rst", Vec::new());
    let card = shell.carded("Would you like to update? [Y/n]").await;
    shell.tap(&card, "n").await;
    if shell.name == "fish" {
        tokio::time::sleep(Duration::from_secs(1)).await;
        shell.press("enter");
    }
    assert_eq!(shell.done("echo fi''rst").await.output.trim(), "first");
    assert_eq!(std::fs::read_to_string(machine.home.join("update")).unwrap(), "n");
}

/// Has the start file of each shell do this after our lines, which setup puts at the top.
fn start_with(home: &Path, bash: &str, zsh: &str, fish: &str) {
    start_files(home);
    for (file, does) in [(".bashrc", bash), (".zshrc", zsh), (".config/fish/config.fish", fish)] {
        let file = home.join(file);
        let ours = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{ours}{does}\n")).unwrap();
    }
}

/// What the start file asks gets the answer that a person writes, with no card yet or none at all,
/// also when a line for the shell waits already. That one runs at the prompt.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_goes_to_what_the_start_file_asks() {
    let asks = [
        ("Would you like to update? [Y/n] ", "yes"),
        ("Enter your choice: ", "2"),
        ("Which environment? ", "staging"),
        ("Press ENTER to continue ", "go"),
        // Nothing here says that it is a question.
        ("Which one, 1 or 2 ", "2"),
    ];
    for (question, answer) in asks {
        for before in [true, false] {
            let mut machine = Machine::start();
            let told = "printf %s \"$told\" > ~/told; sleep 1; printf '' > ~/over";
            let sh = format!("sleep 1.2; printf '{question}'; read -r told; {told}");
            let fish = format!("sleep 1.2; read -P '{question}' told; {told}");
            start_with(&machine.home, &sh, &sh, &fish);
            let (shell, _talk, _watch) = start(&mut machine).await;
            if before {
                shell.say("echo fi''rst", Vec::new());
            }
            wait("the question", || shell.screen().contains(question.trim()).then_some(())).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            shell.say(answer, Vec::new());
            let told = machine.home.join("told");
            wait("an answer", || std::fs::read_to_string(&told).ok().filter(|t| !t.is_empty()))
                .await;
            assert_eq!(std::fs::read_to_string(&told).unwrap(), answer, "{question}");
            // A phone sees no difference between the start file's last program and the prompt, and a
            // line for that program that arrives behind it is refused.
            let over = machine.home.join("over");
            wait("the start file's end", || over.exists().then_some(())).await;
            shell.prompt().await;
            if !before {
                shell.say("echo fi''rst", Vec::new());
            } else if let Some((id, _, true)) = shell.waits("echo fi''rst") {
                // The shell took so long to its prompt on a busy computer that a person has to look.
                shell.row("held/send", &id).await;
            }
            assert_eq!(shell.done("echo fi''rst").await.output.trim(), "first", "{question}");
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(!shell.items().iter().any(|item| matches!(
                &item.what,
                What::Ran { title, .. } if title == answer
            )));
        }
    }
}

/// The same with the question's card up. oh-my-zsh reads one key there and leaves the Enter.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_answers_the_card_of_the_start_file() {
    for (answer, one) in [("yes", ["", "", ""]), ("y", ["-n 1", "-k 1", "-n 1"])] {
        let mut machine = Machine::start();
        let told = "printf %s \"$told\" > ~/told; sleep 1";
        let asks = "sleep 1.2; printf 'Would you like to update? [Y/n] '";
        let [bash, zsh, fish] = one;
        let bash = format!("{asks}; read -r {bash} told; {told}");
        let zsh = format!("{asks}; read -r {zsh} told; {told}");
        let fish =
            format!("sleep 1.2; read {fish} -P 'Would you like to update? [Y/n] ' told; {told}");
        start_with(&machine.home, &bash, &zsh, &fish);
        let (shell, _talk, _watch) = start(&mut machine).await;
        shell.say("echo fi''rst", Vec::new());
        shell.carded("Would you like to update? [Y/n]").await;
        shell.say(answer, Vec::new());
        let told = machine.home.join("told");
        wait("an answer", || std::fs::read_to_string(&told).ok().filter(|told| told == answer))
            .await;
        assert_eq!(shell.done("echo fi''rst").await.output.trim(), "first");
        // It was read, so nothing of it is left to be sent.
        assert!(shell.waits(answer).is_none_or(|(_, waits, held)| !waits && !held), "{answer}");
    }
}

/// Two messages at once: the first is the answer to what stands there. The second was written before
/// the next question came, so it is no answer to that, and only the person sends it to the shell.
#[tokio::test(flavor = "multi_thread")]
async fn what_comes_right_behind_an_answer_waits_for_the_person() {
    let mut machine = Machine::start();
    let told = |name: &str| format!("printf %s \"$told\" > ~/{name}");
    let ask = |question: &str| format!("printf '{question} '; read -r told");
    let sh = [
        ask("Now or later"),
        told("update"),
        "sleep 1".into(),
        ask("Which branch?"),
        told("branch"),
    ];
    let sh = format!("sleep 1.2; {}", sh.join("; "));
    let fish = sh.replace("printf 'Now or later '; read -r", "read -P 'Now or later '");
    let fish = fish.replace("printf 'Which branch? '; read -r", "read -P 'Which branch? '");
    start_with(&machine.home, &sh, &sh, &fish);
    let (shell, _talk, _watch) = start(&mut machine).await;
    let there = |name: &str| std::fs::read_to_string(machine.home.join(name)).ok();
    wait("the first question", || shell.screen().contains("Now or later").then_some(())).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    shell.say("now", Vec::new());
    shell.say("touch second", Vec::new());
    wait("the first answer", || there("update").filter(|told| told == "now")).await;
    wait("held", || shell.waits("touch second").filter(|row| row.2)).await;
    wait("the second question", || shell.screen().contains("Which branch?").then_some(())).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    shell.say("trunk", Vec::new());
    wait("the second answer", || there("branch").filter(|told| !told.is_empty())).await;
    assert_eq!(there("branch").unwrap(), "trunk");
    shell.prompt().await;
    assert!(shell.waits("touch second").is_some_and(|row| row.2));
    assert!(!machine.home.join("work/second").exists());
}

/// Of a start file that ends in a program that reads, everything goes to that program.
#[tokio::test(flavor = "multi_thread")]
async fn what_the_start_file_ends_in_gets_its_lines() {
    let mut machine = Machine::start();
    let stays = "sh -c 'while read -r l; do echo \"$l\" >> ~/got; done'";
    start_with(&machine.home, stays, stays, stays);
    let (shell, _talk, _watch) = start(&mut machine).await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let got = || std::fs::read_to_string(machine.home.join("got")).unwrap_or_default();
    for (line, all) in [("one", "one\n"), ("two", "one\ntwo\n")] {
        shell.say(line, Vec::new());
        wait(line, || (got() == all).then_some(())).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// A start file asks in a line editor, which looks as a prompt does. A line that waits is no answer:
/// the person looks first. What they write then is.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_that_waits_is_no_answer_in_a_line_editor() {
    let mut machine = Machine::start();
    // Longer than a shell without our lines is waited for.
    let told = "printf %s \"$told\" > ~/told; sleep 1";
    let bash = format!("sleep 7; read -e -r -p 'Project name: ' told; {told}");
    let zsh = format!("sleep 7; told=; vared -p 'Project name: ' told; {told}");
    let fish = format!("sleep 7; read -P 'Project name: ' told; {told}");
    start_with(&machine.home, &bash, &zsh, &fish);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.say("echo fi''rst", Vec::new());
    let (first, ..) = wait("held", || shell.waits("echo fi''rst").filter(|row| row.2)).await;
    // The line editor has the terminal a moment before its question shows.
    shell.shows("Project name:").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    shell.say("kala", Vec::new());
    let told = machine.home.join("told");
    wait("an answer", || std::fs::read_to_string(&told).ok().filter(|told| !told.is_empty())).await;
    assert_eq!(std::fs::read_to_string(&told).unwrap(), "kala");
    shell.prompt().await;
    shell.row("held/send", &first).await;
    assert_eq!(shell.done("echo fi''rst").await.output.trim(), "first");
}

/// `kr` comes in a new version while the start file runs, and a line after that waits as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_waits_for_the_first_prompt_also_over_an_update() {
    let mut machine = Machine::start();
    let reads = "sleep 4; read -t 1 stray; echo \"$stray\" > ~/stray; sleep 1";
    let fish = "sleep 5; true > ~/stray; sleep 1";
    start_with(&machine.home, reads, reads, fish);
    let (shell, _talk, _watch) = start(&mut machine).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    machine.restart();
    let connected = || shell.phone.cards.lock().unwrap().first().map(|card| card.link.clone());
    wait("it is back", || (connected() == Some(MachineLink::Connected)).then_some(())).await;
    shell.say("echo fi''rst", Vec::new());
    assert_eq!(shell.done("echo fi''rst").await.output.trim(), "first");
    assert_eq!(std::fs::read_to_string(machine.home.join("stray")).unwrap().trim(), "");
}

/// A start file that waits for any key takes the first one that comes, however long it ran before.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_waits_while_the_start_file_waits_for_a_key() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    // Longer than a shell without our lines is waited for.
    let zsh = "sleep 7\nread -rs -k 1 '?Press any key to go on '\n";
    let bash = "sleep 7\nread -rs -n 1 -p 'Press any key to go on '\n";
    for (file, asks) in [(".zshrc", zsh), (".bashrc", bash)] {
        let file = machine.home.join(file);
        let ours = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, asks.to_owned() + &ours).unwrap();
    }
    let (shell, _talk, _watch) = start(&mut machine).await;
    // fish reads a key in its own editor, which looks as its prompt does.
    if shell.name == "fish" {
        return;
    }
    shell.say("echo fi''rst", Vec::new());
    tokio::time::sleep(Duration::from_secs(9)).await;
    assert!(shell.waits("echo fi''rst").is_some());
    shell.press("enter");
    assert_eq!(shell.done("echo fi''rst").await.output.trim(), "first");
}

/// The list of sessions names a command that runs once, and has below that only what is new.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_command_is_named_once() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let folder = machine.home.join("work/shop/frontend/tools/that/the/shop/uses");
    std::fs::create_dir_all(&folder).unwrap();
    for naps in [folder.join("naps"), machine.home.join("work/naps")] {
        std::fs::write(&naps, "#!/bin/sh\nsleep 2\n").unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&naps, mode).unwrap();
    }
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let long = format!("{} in the afternoon", folder.join("naps").display());
    for (line, title, below) in [
        ("./naps", "./naps", ""),
        ("sleep 2", "sleep 2", ""),
        (
            "sleep 2; echo as many words as a row can hold",
            "sleep 2; echo as many words as a row can",
            "hold",
        ),
        (&long, "naps", "in the afternoon"),
    ] {
        shell.say(line, Vec::new());
        wait(line, || {
            let now = shell.now();
            let works = matches!(now.state, SessionState::Working { .. });
            (works && now.title == title && now.line == below).then_some(())
        })
        .await;
        shell.done(line).await;
        shell.over(line).await;
    }
}

/// A shell without our lines never says that it is at its prompt. What waits for it is typed all
/// the same, and a program that this starts gets what is said to it.
#[tokio::test(flavor = "multi_thread")]
async fn lines_wait_for_a_shell_without_marks_too() {
    let mut machine = Machine::start();
    std::fs::create_dir_all(machine.home.join(".config/fish")).unwrap();
    for file in [".zshrc", ".bashrc", ".bash_profile", ".config/fish/config.fish"] {
        std::fs::write(machine.home.join(file), "touch ~/begun\nsleep 1.2\n").unwrap();
    }
    let (shell, _talk, _watch) = start(&mut machine).await;
    let begun = machine.home.join("begun");
    wait("the start file", || begun.exists().then_some(())).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let work = machine.home.join("work");
    let there = |name: &'static str| {
        let file = work.join(name);
        wait(name, move || file.exists().then_some(()))
    };
    shell.say("touch one", Vec::new());
    shell.say("sh -c 'touch asks; read -r said; echo $said > said'", Vec::new());
    there("one").await;
    there("asks").await;
    // Until the phones have it in front. An answer from before that is for the shell, and refused.
    wait("it in front", || (shell.now().title == "sh").then_some(())).await;
    shell.say("yes", Vec::new());
    // The shell makes the file before `echo` writes into it.
    let said = || std::fs::read_to_string(work.join("said")).ok().filter(|said| !said.is_empty());
    assert_eq!(wait("what it was told", said).await, "yes\n");
    shell.back().await;
    shell.say("touch two", Vec::new());
    there("two").await;
}

/// Something stands at the prompt that the shell doesn't put aside, so the line that waited for it
/// is given up. What was sent after it may count on it, and isn't run without it.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_sent_after_a_line_that_is_given_up_waits_too() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let work = machine.home.join("work");
    std::fs::create_dir_all(work.join("project")).unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(shell.deaf()).await;
    // What a command leaves running prints there again and again.
    shell.begin("sh -c 'until [ -e quiet ]; do sleep 0.2; echo busy; done' & sleep 2").await;
    shell.say("cd project", Vec::new());
    shell.say("touch built", Vec::new());
    let (first, ..) = wait("held", || shell.waits("cd project").filter(|row| row.2)).await;
    std::fs::write(work.join("quiet"), "").unwrap();
    // At once, and not when it was given up as well.
    tokio::time::sleep(Duration::from_millis(700)).await;
    let (second, ..) = shell.waits("touch built").filter(|row| row.2).expect("held as well");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!work.join("built").exists());
    // Now it is quiet there, and the person sends both.
    for (id, line) in [(first, "cd project"), (second, "touch built")] {
        shell.press("ctrl+c");
        tokio::time::sleep(Duration::from_secs(1)).await;
        shell.row("held/send", &id).await;
        shell.done(line).await;
        shell.back().await;
    }
    assert!(work.join("project/built").exists());
}

/// An apostrophe opens a quote. The message after that is a line of its own and not the rest.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_right_after_an_unfinished_line_is_not_lost() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    // Before its first prompt, no shell can tell.
    shell.run("echo zero").await;
    // The second one ends like a loop's first line.
    for (at, line) in ["echo it's fine", "echo it's what I do;"].into_iter().enumerate() {
        let touch = format!("touch made-{at}");
        let made = machine.home.join(format!("work/made-{at}"));
        shell.say(line, Vec::new());
        tokio::time::sleep(Duration::from_secs(1)).await;
        shell.say(&touch, Vec::new());
        // On a slow machine it comes after the card, which stays.
        wait("behind it", || shell.waits(&touch).filter(|row| row.1)).await;
        let card = shell.carded("Not run yet: the shell waits for more").await;
        assert!(!made.exists());
        shell.tap(&card, "ctrl+c").await;
        let (id, ..) = wait("held", || shell.waits(&touch).filter(|row| row.2)).await;
        shell.row("held/send", &id).await;
        shell.done(&touch).await;
        assert!(made.exists());
        shell.over(&touch).await;
    }
}

/// A loop and a heredoc, each line a message, with time to write it.
#[tokio::test(flavor = "multi_thread")]
async fn a_loop_can_be_sent_line_by_line() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    // Before its first prompt, no shell can tell.
    shell.run("echo zero").await;
    let fish = shell.name == "fish";
    let (first, last) = if fish { ("for i in 1 2", "end") } else { ("for i in 1 2; do", "done") };
    let mut blocks = vec![(vec![first, "echo n-$i", "echo m-$i", last], "n-2")];
    if !fish {
        blocks.push((vec!["cat <<EOF", "one", "two", "EOF"], "two"));
        blocks.push((vec!["if true", "then echo yes-$((1+1))", "fi"], "yes-2"));
    }
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    for (lines, shows) in blocks {
        for line in lines {
            shell.say(line, Vec::new());
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
        let refused = shell.phone.refused.lock().unwrap().clone();
        assert_eq!(refused, Some(Vec::new()));
        wait(shows, || {
            shell.items().into_iter().find(|item| {
                matches!(&item.what, What::Ran { output, state, .. }
                    if *state != RunState::Running && plain(output).lines().any(|l| l == shows))
            })
        })
        .await;
        shell.back().await;
    }
}

/// A program that turns to a secret question without throwing away what was typed before.
const SECRET: &str = r#"
import os, sys, termios, time
print("works", flush=True)
while not os.path.exists("ask"):
    time.sleep(0.1)
now = termios.tcgetattr(0)
now[3] &= ~termios.ECHO
termios.tcsetattr(0, termios.TCSANOW, now)
print("Password: ", end="", flush=True)
word = sys.stdin.readline().strip()
now[3] |= termios.ECHO
termios.tcsetattr(0, termios.TCSANOW, now)
print("\ngot <" + word + ">")
"#;

/// A line that was sent while the command worked is for the prompt, and answers no question for a
/// password that comes later.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_line_answers_no_password_question() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    // The first prompt changes what is in front, and refuses what was sent before it.
    shell.run("echo zero").await;
    let terminal = shell.terminal();
    std::fs::write(machine.home.join("work/secret.py"), SECRET).unwrap();
    // Each asks once this is there.
    let ask = machine.home.join("work/ask");
    let mut lines = vec![
        r#"bash -c 'until [ -e ask ]; do sleep 1; done; read -s -p "Password: " x; echo; echo "got <$x>"'"#,
        "python3 secret.py",
    ];
    // Each gives what it runs a terminal of its own, which takes a line at once.
    if cfg!(target_os = "linux") {
        lines.push("script -qec 'python3 secret.py' /dev/null");
        // What looks like a prompt at first sight is none.
        lines.push(r#"script -qec 'printf "Reading 45%%"; python3 secret.py' /dev/null"#);
        lines.push(r#"script -qec 'printf "Reading 45%% "; python3 secret.py' /dev/null"#);
        lines.push(r#"script -qec 'printf "Loading ##"; python3 secret.py' /dev/null"#);
    }
    let sudo = std::process::Command::new("sudo").args(["-n", "true"]).output();
    if sudo.is_ok_and(|done| done.status.success()) {
        lines.push("sudo python3 secret.py");
    }
    for (at, line) in lines.into_iter().enumerate() {
        shell.begin(line).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (next, then) = (format!("echo next-{at}"), format!("echo then-{at}"));
        shell.say(&next, Vec::new());
        shell.say(&then, Vec::new());
        wait("both wait", || shell.waits(&then).filter(|row| row.1)).await;
        wait("both wait", || shell.waits(&next).filter(|row| row.1)).await;
        // One that may read is offered the line for a moment, although its row says that it waits.
        tokio::time::sleep(Duration::from_secs(1)).await;
        std::fs::write(&ask, "").unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        terminal.type_in(b"pw\r".to_vec());
        let done = shell.done(line).await;
        std::fs::remove_file(&ask).unwrap();
        assert!(done.output.contains("got <pw>"), "{line}: {}", done.output);
        // It slept, so the line wasn't even tried on it. Only Linux tells.
        let tried = at == 0 && cfg!(target_os = "linux") && done.output.contains("echo next");
        assert!(!tried, "{}", done.output);
        for text in [next, then] {
            let held = || shell.waits(&text).filter(|row| row.2);
            let ran = || {
                shell
                    .items()
                    .into_iter()
                    .find(|item| matches!(&item.what, What::Ran { title, .. } if *title == text))
            };
            wait("it ran or is held", || (held().is_some() || ran().is_some()).then_some(())).await;
            if let Some((id, ..)) = held() {
                shell.row("held/delete", &id).await;
            }
        }
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// What a program didn't read becomes no command by itself where it may have been an answer, or
/// where its first line has run already.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_that_was_for_a_program_is_not_run_by_itself() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    let work = machine.home.join("work");
    let held = |text: &'static str| {
        let shell = &shell;
        async move { wait("held", || shell.waits(text).filter(|row| row.2)).await.0 }
    };

    // It reads the first line, runs it and ends.
    shell.begin(r#"bash -c 'IFS= read -r x; eval "$x"'"#).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let two = "echo A >> log\necho B >> log";
    shell.say(two, Vec::new());
    let id = held(two).await;
    shell.back().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(std::fs::read_to_string(work.join("log")).unwrap(), "A\n");
    shell.row("held/delete", &id).await;

    // It asks before it reads.
    shell.begin(r#"sh -c 'sleep 1; printf "Name: "; sleep 2; read name'"#).await;
    let asks = || {
        let mut items = shell.items().into_iter();
        items.any(|item| matches!(item.what, What::Ran { output, .. } if output.contains("Name:")))
    };
    wait("it asks", || asks().then_some(())).await;
    shell.say("touch answered", Vec::new());
    let id = held("touch answered").await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    shell.press("enter");
    shell.back().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!work.join("answered").exists());
    shell.row("held/delete", &id).await;

    // A line that the person has sent on stays sent, whatever comes after it.
    if cfg!(target_os = "linux") {
        shell.begin("script -qec 'sleep 5' /dev/null").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        shell.say("touch sent", Vec::new());
        shell.row("held/send", &held("touch sent").await).await;
        shell.say("touch later", Vec::new());
        let id = held("touch later").await;
        wait("the sent line", || work.join("sent").exists().then_some(())).await;
        assert!(!work.join("later").exists());
        shell.row("held/delete", &id).await;
    }
}

/// A program reads a line, works for a moment and reads the next one. What comes meanwhile was for
/// it as well, and is no command for the shell.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_for_a_program_that_is_busy_for_a_moment_is_no_command() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    let work = machine.home.join("work");
    // Between its two questions it is busy until it is told to go on.
    let talks = "printf '>> '; read a; until [ -e on ]; do sleep 0.1; done; printf '>> '; read b\n";
    std::fs::write(work.join("talks"), talks).unwrap();
    let printed = |command: &str, text: &str| {
        let output = shell.items().into_iter().rev().find_map(|item| match item.what {
            What::Ran { title, output, .. } if title == command => Some(plain(&output)),
            _ => None,
        });
        output.map_or(0, |output| output.matches(text).count())
    };
    let held = |text: &'static str| {
        let shell = &shell;
        async move { wait("held", || shell.waits(text).filter(|row| row.2)).await.0 }
    };
    // While the line before is still on its way, and after that.
    for gap in [100, 600] {
        shell.begin("sh ./talks").await;
        wait("the first question", || (printed("sh ./talks", ">>") == 1).then_some(())).await;
        shell.say("touch one", Vec::new());
        tokio::time::sleep(Duration::from_millis(gap)).await;
        // One is tried, and the other comes behind it.
        shell.say("touch two", Vec::new());
        shell.say("touch three", Vec::new());
        let (two, three) = (held("touch two").await, held("touch three").await);
        std::fs::write(work.join("on"), "").unwrap();
        wait("the second question", || (printed("sh ./talks", ">>") == 2).then_some(())).await;
        shell.say("touch four", Vec::new());
        shell.done("sh ./talks").await;
        shell.back().await;
        std::fs::remove_file(work.join("on")).unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        for name in ["one", "two", "three", "four"] {
            assert!(!work.join(name).exists(), "{name}");
        }
        shell.row("held/delete", &three).await;
        shell.row("held/send", &two).await;
        wait("what the person sent", || work.join("two").exists().then_some(())).await;
        shell.back().await;
        std::fs::remove_file(work.join("two")).unwrap();
    }

    // After the answer to its question, a program needs no more: the next line is a command.
    let asks = r#"bash -c 'read -p "Name: " x; sleep 3; echo "hi $x"'"#;
    shell.begin(asks).await;
    wait("its question", || (printed(asks, "Name:") == 1).then_some(())).await;
    shell.say("Riley", Vec::new());
    tokio::time::sleep(Duration::from_secs(1)).await;
    shell.say("touch after", Vec::new());
    let done = shell.done(asks).await;
    assert!(done.output.contains("hi Riley"), "{}", done.output);
    wait("the next command", || work.join("after").exists().then_some(())).await;
    shell.back().await;

    // Of two that come at once, as from two phones, it reads one and ends, at once or a moment later.
    // The other was an answer too. If a busy computer gets to that one only later, it is refused, or
    // the next command if the phone hadn't seen the program, and then the two are sent once more.
    let ran = || {
        shell.items().into_iter().rev().find_map(|item| match item.what {
            What::Ran { title, .. } if title == "touch both" => Some(item.id),
            _ => None,
        })
    };
    for more in ["0.2", "0.8"] {
        let mut again = 0;
        let both = loop {
            let asks =
                format!(r#"bash -c 'read -p "Name: " x; sleep {more}; echo "hello {again} $x"'"#);
            let last = ran();
            shell.begin(&asks).await;
            wait("its question", || (printed(&asks, "Name:") == 1).then_some(())).await;
            let said = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
            *shell.phone.refused.lock().unwrap() = Some(Vec::new());
            shell.say("Riley", Vec::new());
            shell.say("touch both", Vec::new());
            let done = shell.done(&asks).await;
            assert!(done.output.contains(&format!("hello {again} Riley")), "{}", done.output);
            let refused = || shell.phone.refused.lock().unwrap().as_ref()?.first().cloned();
            let what = || {
                let held = shell.waits("touch both").filter(|row| row.2).map(|row| (row.0, true));
                held.or_else(|| Some((ran().filter(|id| last.as_ref() != Some(id))?, false)))
                    .or_else(|| Some((refused()?.0, false)))
            };
            let (id, held) = wait("what became of the other", what).await;
            if let Some((id, why)) = refused() {
                assert!(why.starts_with("The program changed"), "{more}: {why}");
                talk.cancel(id);
                let gone = || (*shell.phone.failed.lock().unwrap() == 0).then_some(());
                wait("no message", gone).await;
                break None;
            }
            if held {
                break Some(id);
            }
            // Its name says when it was looked at.
            let at = id.split('-').nth(1).and_then(|at| at.parse::<u128>().ok()).unwrap();
            assert!(at > said + 150 && again < 9, "{more}: {id} was said at {said}, and it ran");
            shell.back().await;
            std::fs::remove_file(work.join("both")).unwrap();
            again += 1;
        };
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!work.join("both").exists(), "{more}");
        *shell.phone.refused.lock().unwrap() = None;
        let Some(both) = both else { continue };
        shell.row("held/delete", &both).await;
        wait("it is gone", || shell.waits("touch both").is_none().then_some(())).await;
    }
}

/// sudo and its like take a line at once, whether something behind them reads or not. A shell there
/// that stands at its prompt does.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_line_goes_to_a_shell_behind_sudo() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    let work = machine.home.join("work");
    // Inside the quotes: a bash that runs one command for somebody drops the prompt it is given.
    let mut lines = vec![
        r#"script -qec "env PS1='in-here# ' sh" /dev/null"#,
        r#"script -qec "env PS1='db> ' sh" /dev/null"#,
    ];
    let sudo = std::process::Command::new("sudo").args(["-n", "true"]).output();
    if sudo.is_ok_and(|done| done.status.success()) {
        lines.push("sudo env PS1='root# ' sh");
    }
    for (at, line) in lines.into_iter().enumerate() {
        shell.start_program(line).await;
        let output = || {
            shell.items().into_iter().rev().find_map(|item| match item.what {
                What::Ran { title, output, .. } if title == line => Some(plain(&output)),
                _ => None,
            })
        };
        let prompt = || {
            let output = output()?;
            output.trim_end().ends_with(['#', '>']).then_some(())
        };
        wait("its prompt", prompt).await;
        let file = format!("there-{at}");
        shell.say(&format!("touch {file}"), Vec::new());
        wait("it ran", || work.join(&file).exists().then_some(())).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        // While something runs there that may ask for a password, nothing goes in.
        shell.say("sleep 3", Vec::new());
        tokio::time::sleep(Duration::from_secs(1)).await;
        shell.say("touch later", Vec::new());
        let id = wait("held", || shell.waits("touch later").filter(|row| row.2)).await.0;
        shell.row("held/delete", &id).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        shell.say("exit", Vec::new());
        shell.back().await;
        assert!(!work.join("later").exists());
    }
}

/// Its words about the key that ends a wait go over several rows there, and the page above them can
/// say the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_pager_in_a_narrow_terminal_shows_stop_only_while_it_waits() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let (id, session, phone) = (shell.machine.clone(), shell.session.clone(), shell.phone.clone());
    let _terminal = shell.core.terminal(id, session, TermSize { cols: 30, rows: 24 }, phone);
    wait("the width", || (shell.now().size.cols == 30).then_some(())).await;
    let stops = || shell.now().commands.iter().any(|command| command.id == "screen/stop");
    let work = machine.home.join("work");
    std::fs::write(work.join("grows"), "one\ntwo\n").unwrap();
    shell.start_program("less +F grows").await;
    shell.offers("screen/stop").await;
    shell.button("screen/stop", None).await;
    wait("no Stop", || (!stops()).then_some(())).await;
    shell.button("screen/quit", None).await;
    shell.back().await;

    // The last line that fits goes on below, so the pager's own words come right behind it.
    let last = format!("{:>60} and more", "(interrupt to abort)");
    std::fs::write(work.join("page"), format!("{}{last}\nend\n", "\n".repeat(21))).unwrap();
    shell.start_program("less page").await;
    shell.shows("abort").await;
    wait("no Stop", || (!stops()).then_some(())).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!stops(), "{:?}", shell.now());
    shell.button("screen/quit", None).await;
    shell.back().await;
}

/// A question comes up just as a phone sends something, so nobody knows whether that is the answer.
/// It isn't typed as a command later unless the person says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_that_meets_a_new_question_is_no_command() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let asks = match shell.name.as_str() {
        "zsh" => "sh -c 'sleep 3'; read 'name?Name: '; echo \"hi $name\"",
        // It reads with its line editor, which gets no line that was for something else.
        "fish" => return,
        _ => "sh -c 'sleep 3'; read -p 'Name: ' name; echo \"hi $name\"",
    };
    let prompt = shell.now().front;
    shell.begin(asks).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let program = shell.now().front;
    wait("the question", || (shell.now().front != program).then_some(())).await;
    // Sent to the prompt before the command, and to its first program.
    for (before, line) in [(prompt, "touch wrong"), (program, "touch wrong wrong")] {
        let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
        shell.core.say(machine_id, session, before, line.to_owned(), Vec::new(), When::Queue);
        wait("held", || shell.waits(line).filter(|row| row.2)).await;
    }
    shell.say("Riley", Vec::new());
    assert!(shell.done(asks).await.output.ends_with("hi Riley"));
    shell.back().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!machine.home.join("work/wrong").exists(), "it ran");
}

/// A command leaves the full screen on, and a line is sent before the next prompt is there.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_is_typed_on_a_full_screen_that_a_command_left() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let slow = match shell.name.as_str() {
        "fish" => "function fish_prompt; sleep 2; echo '$ '; end",
        "zsh" => "setopt promptsubst; PS1='$(sleep 2)$ '",
        _ => "PS1='$(sleep 2)$ '",
    };
    shell.run(slow).await;
    let leaves = r"printf '\033[?1049h'";
    shell.say(leaves, Vec::new());
    shell.done(leaves).await;
    shell.say("echo typed", Vec::new());
    assert_eq!(shell.done("echo typed").await.output.trim(), "typed");
}

/// Stop is tapped as a command ends by itself and the first line that waited begins. It is too late
/// for the one and not meant for the other, but nothing more starts by itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_that_comes_too_late_holds_what_waits() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("sleep 3").await;
    let seen = shell.now().front;
    shell.say("sleep 2; echo two", Vec::new());
    shell.say("touch three", Vec::new());
    let row = || {
        shell.items().into_iter().find_map(|item| match item.what {
            What::Said { text, queued, held, .. } if text == "touch three" => Some((queued, held)),
            _ => None,
        })
    };
    wait("it waits", || row().filter(|(queued, _)| *queued)).await;
    wait("the next one", || (shell.now().title == "sleep 2; echo two").then_some(())).await;
    let (machine_id, session) = (shell.machine.clone(), shell.session.clone());
    let stop = shell.core.run(machine_id, session, seen, "shell/stop".into(), None).await;
    let why = format!("{:?}", stop.expect_err("it had ended"));
    assert!(why.contains("already ended"), "{why}");
    wait("held", || row().filter(|(_, held)| *held)).await;
    let done = shell.done("sleep 2; echo two").await;
    assert_eq!((done.state, done.output.trim()), (RunState::Good, "two"));
    shell.over("sleep 2; echo two").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!machine.home.join("work/three").exists(), "a held line ran");
}

const UNTIL_GO: &str = "sh -c 'while [ ! -e go ]; do sleep 0.1; done'";

/// The main process is killed or updated while lines wait for the end of a command. That still runs
/// after it, so nothing was typed meanwhile: they run once, in their order.
#[tokio::test(flavor = "multi_thread")]
async fn lines_go_on_waiting_when_the_main_process_starts_again() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    let (ran, go) = (machine.home.join("work/ran"), machine.home.join("work/go"));
    let arrived = || shell.core.unconfirmed().is_empty().then_some(());
    for (name, killed) in [("a", true), ("b", false)] {
        shell.start_program(UNTIL_GO).await;
        for number in 1..=2 {
            shell.say(&format!("echo {name}{number} >> ran"), Vec::new());
            wait("it arrived", arrived).await;
        }
        // Until neither is being offered to the program any more.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        match killed {
            true => machine.kill(),
            false => machine.restart(),
        }
        shell.say(&format!("echo {name}3 >> ran"), Vec::new());
        wait("it arrived", arrived).await;
        std::fs::write(&go, "").unwrap();
        let last = format!("{name}3\n");
        let text = || std::fs::read_to_string(&ran).unwrap_or_default();
        wait("all of them", || text().ends_with(&last).then_some(())).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let all: String = (1..=3).map(|number| format!("{name}{number}\n")).collect();
        assert_eq!(text(), all);
        std::fs::remove_file(&ran).unwrap();
        std::fs::remove_file(&go).unwrap();
        shell.over(&format!("echo {name}3 >> ran")).await;
    }
}

/// The person's start file ends in another shell, whose aliases are then what a new session can start.
#[tokio::test(flavor = "multi_thread")]
async fn a_shell_that_turns_into_another_offers_its_aliases() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let login = kr_hold::user().expect("an account").shell;
    let (file, others) = match login.file_name().and_then(|name| name.to_str()) {
        Some("fish") => (".config/fish/config.fish", ["bash", "zsh"]),
        Some("zsh") => (".zshrc", ["bash", "fish"]),
        _ => (".bashrc", ["fish", "zsh"]),
    };
    let runs = |name: &&str| {
        let tried = std::process::Command::new(name).args(["-c", "true"]).status();
        tried.is_ok_and(|status| status.success())
    };
    // There may be no other one.
    let Some(next) = others.into_iter().find(runs) else { return };
    let file = machine.home.join(file);
    let lines = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{lines}\nexec {next}\n")).unwrap();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let offered =
        || shell.phone.cards.lock().unwrap()[0].apps.iter().any(|app| app.id == "alias/greet");
    wait("the alias", || offered().then_some(())).await;
}

/// A line is deleted, or held by a Stop, and then the main process is killed. The command before it
/// goes on, and nothing comes behind it.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_that_was_taken_back_stays_so_after_a_kill() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    let (work, go) = (machine.home.join("work"), machine.home.join("work/go"));
    let busy = r#"sh -c "trap '' INT; while [ ! -e go ]; do sleep 0.1; done""#;
    for deleted in [true, false] {
        shell.start_program(busy).await;
        shell.say("touch back", Vec::new());
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (id, ..) = wait("it waits", || shell.waits("touch back").filter(|row| row.1)).await;
        match deleted {
            true => shell.row("held/delete", &id).await,
            false => {
                shell.press("ctrl+c");
                wait("held", || shell.waits("touch back").filter(|row| row.2)).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        machine.kill();
        std::fs::write(&go, "").unwrap();
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!work.join("back").exists(), "deleted: {deleted}");
        assert_eq!(shell.waits("touch back").is_some_and(|row| row.2), !deleted);
        std::fs::remove_file(&go).unwrap();
    }
}

/// Somebody types at the computer while the shell of a session that is to start a program still
/// starts. The program's line doesn't join theirs, and the person sends it later.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_line_does_not_join_what_somebody_types() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    for file in [".zshrc", ".bashrc", ".config/fish/config.fish"] {
        let lines = std::fs::read_to_string(machine.home.join(file)).unwrap();
        std::fs::write(machine.home.join(file), lines + "\nsleep 6\n").unwrap();
    }
    let (shell, _talk, _watch) = start_app(&mut machine, Some("nano")).await;
    let terminal = shell.terminal();
    // What is typed before the terminal is open isn't sent if another program is in front by then.
    let open = || !shell.phone.drawn.lock().unwrap().is_empty();
    wait("the terminal", || open().then_some(())).await;
    terminal.type_in(b"echo half".to_vec());
    let (id, ..) = wait("held", || shell.waits("nano").filter(|row| row.2)).await;
    terminal.type_in(b"-line\r".to_vec());
    assert_eq!(shell.done("echo half-line").await.output.trim(), "half-line");
    shell.back().await;
    shell.row("held/send", &id).await;
    wait("it runs", || (shell.now().app.as_deref() == Some("nano")).then_some(())).await;
}

/// These lines come first in the start files, and Python only counts how often it is started.
fn before_the_prompt(home: &Path, lines: &str) {
    start_files(home);
    for file in [".zshrc", ".bashrc", ".config/fish/config.fish"] {
        let rest = std::fs::read_to_string(home.join(file)).unwrap();
        let lines = format!("alias python3='echo once >> ~/count'\n{lines}\n{rest}");
        std::fs::write(home.join(file), lines).unwrap();
    }
}

/// Until the holder has what the next main process would begin with.
async fn is_noted(holder: &mut kr_hold::Conn) {
    wait("it is noted", || {
        let request = kr_hold::proto::Request::named(1, "stashed", "kr");
        holder.ask(request, b"").unwrap().0.found.then_some(())
    })
    .await;
}

/// The main process ends while the start file still prints, long before the session is quiet. The
/// next one starts the program all the same.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_starts_also_after_a_crash_in_the_first_moments() {
    let mut machine = Machine::start();
    let prints = "sh -c 'while [ ! -e ~/enough ]; do echo .; sleep 0.2; done'";
    before_the_prompt(&machine.home, prints);
    let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    let socket = machine.home.join(".kalareach/run/s").join(&shell.session);
    let mut holder = kr_hold::Conn::connect(&socket, "test", false).unwrap();
    let started = Instant::now();
    is_noted(&mut holder).await;
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    machine.kill();
    std::fs::write(machine.home.join("enough"), "").unwrap();
    let count = machine.home.join("count");
    let ran = || std::fs::read_to_string(&count).unwrap_or_default().lines().count();
    wait("it runs", || (ran() > 0).then_some(())).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(ran(), 1);
}

/// The session's holder has no room left, so it can't be noted that the program is typed. A crash
/// then would have it typed once more: nothing is typed until there is room.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_is_not_typed_before_that_is_noted() {
    let mut machine = Machine::start();
    // The screen gets longer once there is no room, and so does what is kept of it.
    let full = "sh -c 'while [ ! -e ~/full ]; do sleep 0.1; done; \
                od -An -tx1 -N3000 /dev/urandom'";
    before_the_prompt(&machine.home, full);
    let (shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    let count = machine.home.join("count");
    let ran = || std::fs::read_to_string(&count).unwrap_or_default().lines().count();
    let socket = machine.home.join(".kalareach/run/s").join(&shell.session);
    let mut holder = kr_hold::Conn::connect(&socket, "test", false).unwrap();
    is_noted(&mut holder).await;
    let mut keep = |bytes: usize| {
        let request = kr_hold::proto::Request::named(1, "stash", "rest");
        holder.ask(request, &vec![0; bytes]).unwrap().0.error.is_none()
    };
    // What is kept already takes a part of the 16 MiB.
    let all = 16 * 1024 * 1024;
    assert!((0..256).any(|part| keep(all - part * 1024)), "no room for the test's own");
    std::fs::write(machine.home.join("full"), "").unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    machine.kill();
    assert!(keep(0));
    wait("it runs", || (ran() > 0).then_some(())).await;
    tokio::time::sleep(Duration::from_secs(7)).await;
    assert_eq!(ran(), 1);
}

/// A program in the start file reads without a word. What the phone starts is for the prompt.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_is_not_typed_into_one_of_the_start_file() {
    let mut machine = Machine::start();
    let reads = "sh -c '(sleep 8; kill $$) & exec head -n 1 > ~/took'";
    before_the_prompt(&machine.home, reads);
    let (_shell, _talk, _watch) = start_app(&mut machine, Some("python")).await;
    let read = |name: &str| std::fs::read_to_string(machine.home.join(name)).unwrap_or_default();
    wait("it runs", || (!read("count").is_empty()).then_some(())).await;
    assert_eq!((read("took"), read("count")), (String::new(), "once\n".to_owned()));
}

/// The command that lines wait for ends while no main process runs. The last one may have typed the
/// first of them, so only the person sends them.
#[tokio::test(flavor = "multi_thread")]
async fn lines_that_may_have_run_meanwhile_are_not_typed_again() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    shell.start_program(UNTIL_GO).await;
    let lines = ["cd ..", "touch work/two"];
    for line in lines {
        shell.say(line, Vec::new());
        wait("it arrived", || shell.core.unconfirmed().is_empty().then_some(())).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    // What the phone says before it knows of that may count on those lines.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    machine.kill_and(|home| {
        std::fs::write(home.join("work/go"), "").unwrap();
        std::thread::sleep(Duration::from_millis(500));
    });
    shell.say("touch work/behind behind", Vec::new());
    let refused = || shell.phone.refused.lock().unwrap().as_ref()?.first().cloned();
    talk.cancel(wait("refused", refused).await.0);
    let mut held = Vec::new();
    for line in lines {
        held.push(wait("held", || shell.waits(line).filter(|row| row.2)).await.0);
    }
    let why = format!("why-{}", held[0]);
    wait("why", || shell.items().iter().any(|item| item.id == why).then_some(())).await;
    shell.back().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let work = machine.home.join("work");
    assert!(!work.join("two").exists(), "a line ran by itself");
    assert!(!work.join("behind").exists(), "a line ran without the one before it");
    for (line, id) in lines.iter().zip(&held) {
        shell.row("held/send", id).await;
        assert_eq!(shell.done(line).await.state, RunState::Good);
    }
    assert!(work.join("two").exists(), "it didn't run");
}

/// A message of two lines comes while a loop of the shell's own runs, which ends a moment later.
#[tokio::test(flavor = "multi_thread")]
async fn two_lines_that_come_as_a_loop_ends_run_once() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    let work = machine.home.join("work");
    let busy = match shell.name.as_str() {
        "fish" => "while not test -e go; end",
        _ => "while [ ! -e go ]; do :; done",
    };
    for round in 0..10u64 {
        shell.say(busy, Vec::new());
        wait("it runs", || matches!(shell.now().state, SessionState::Working { .. }).then_some(()))
            .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        shell.say(&format!("echo a-{round} >> two\necho b-{round} >> two"), Vec::new());
        tokio::time::sleep(Duration::from_millis(20 + round * 35)).await;
        std::fs::write(work.join("go"), "").unwrap();
        wait("both", || {
            let text = std::fs::read_to_string(work.join("two")).unwrap_or_default();
            text.contains(&format!("b-{round}")).then_some(())
        })
        .await;
        shell.back().await;
        std::fs::remove_file(work.join("go")).unwrap();
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    let text = std::fs::read_to_string(work.join("two")).unwrap();
    let expected: String = (0..10).map(|at| format!("a-{at}\nb-{at}\n")).collect();
    assert_eq!(text, expected);
}

/// A phone that comes back sends all that waited on it for the program that it saw last. The shell
/// itself may be in front by then, and runs none of it before what waits for its prompt already.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_runs_behind_those_that_wait() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    let at = |name: &str| machine.home.join(name).display().to_string();
    let (seen, gone, done, ran) = (at("seen"), at("gone"), at("done"), at("ran"));
    let waits = |text: &str| {
        shell.items().into_iter().find(
            |item| matches!(&item.what, What::Said { text: t, queued: true, .. } if t == text),
        )
    };
    // Once it prints, it has started for sure. Until then nobody can say for what a message is.
    let program = format!("sh -c 'echo started; until [ -e {gone} ]; do sleep 0.1; done'");
    let started = || {
        let output = shell.items().into_iter().rev().find_map(|item| match item.what {
            What::Ran { output, state: RunState::Running, .. } => Some(plain(&output)),
            _ => None,
        });
        output.filter(|output| output.contains("started")).map(drop)
    };
    // A loop of the shell's own.
    let own = |file: &str| match shell.name.as_str() {
        "fish" => format!("while [ ! -e {file} ]; end"),
        _ => format!("while [ ! -e {file} ]; do :; done"),
    };
    let question = if shell.name == "zsh" { "read 'x?Name? '" } else { "read -p 'Name? ' x" };
    shell.run("echo ready").await;
    let front = shell.now().front;
    let say = |text: &str| {
        let (machine, session) = (shell.machine.clone(), shell.session.clone());
        shell.core.say(machine, session, front, text.to_owned(), Vec::new(), When::Queue);
    };
    let read = || std::fs::read_to_string(&ran).unwrap_or_default();
    let (first, second) = (format!("echo first >> {ran}"), format!("echo second >> {ran}"));
    let working = || matches!(shell.now().state, SessionState::Working { .. }).then_some(());
    say(&format!("{}; {program}; {}", own(&seen), own(&done)));
    // Its program comes once the command is known, so that the phone is one program behind.
    wait("it runs", working).await;
    std::fs::write(&seen, "").unwrap();
    wait("its program", started).await;
    say(&first);
    wait("it waits", || waits(&first)).await;
    std::fs::write(&gone, "").unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    say(&second);
    tokio::time::sleep(Duration::from_millis(100)).await;
    std::fs::write(&done, "").unwrap();
    wait("both", || (read().lines().count() == 2).then_some(())).await;
    assert_eq!(read(), "first\nsecond\n");

    // But an answer goes to the question of the shell itself, whatever waits. fish asks with the
    // editor of its prompt, and leaves what waited to the person.
    if shell.name == "fish" {
        return;
    }
    std::fs::remove_file(&gone).unwrap();
    std::fs::remove_file(&ran).unwrap();
    shell.over(&second).await;
    shell.say(&format!("{program}; {question}; echo $x >> {ran}"), Vec::new());
    wait("its program", started).await;
    shell.say(&first, Vec::new());
    wait("it waits", || waits(&first)).await;
    std::fs::write(&gone, "").unwrap();
    let asks = || matches!(shell.now().state, SessionState::NeedsYou { .. }).then_some(());
    wait("the question", asks).await;
    shell.say("kala", Vec::new());
    wait("the answer, and what waited", || (read().lines().count() == 2).then_some(())).await;
    assert_eq!(read(), "kala\nfirst\n");
}

/// Puts vim's cursor on what is shown. The row may be another one afterwards, so the cursor is
/// looked for in what it says. On a computer with much else to do the cursor may give up on its way,
/// and a person taps again.
async fn tap(shell: &Shell, text: &str, col: u32) {
    shell.shows(text).await;
    for _ in 0..4 {
        let screen = shell.phone.screen.lock().unwrap().clone().expect("a screen");
        let row = screen.rows.iter().position(|row| plain(row).contains(text));
        let row = row.unwrap_or_else(|| panic!("no {text:?} in {:?}", screen.rows)) as u32;
        let front = shell.now().front;
        let (machine, session) = (shell.machine.clone(), shell.session.clone());
        shell.core.move_cursor(machine, session, front, row, col);
        let there = wait("the cursor", || {
            let screen = shell.phone.screen.lock().unwrap().clone()?;
            let cursor = screen.cursor.filter(|cursor| cursor.col == col)?;
            plain(&screen.rows[cursor.row as usize]).contains(text).then_some(())
        });
        if tokio::time::timeout(Duration::from_secs(4), there).await.is_ok() {
            return;
        }
    }
    panic!("the cursor didn't come to {text:?}");
}
