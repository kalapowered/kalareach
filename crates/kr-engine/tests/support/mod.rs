// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Runs the hostile plugin (`hostile`, beside this folder) for the tests here, with a host that notes all that
//! it hears.

#![allow(dead_code)]

use kr_engine::api::{
    self, Error, Event, Hook, Host as HostInfo, On, Os, Piece, Reply, Role, Start, Want,
};
use kr_engine::{Asked, Code, Down, Host, Instance, Level, Limits, Local, May};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Longer than anything here takes on a busy computer.
const LONG: Duration = Duration::from_secs(60);

/// The module, built once for all tests of a run.
pub fn module() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hostile");
        // A folder of its own: the lock on the other one is held while the tests run.
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("hostile");
        let build = Command::new(env!("CARGO"))
            .args(["build", "--release", "--locked", "--quiet"])
            .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
            .arg(&target)
            .current_dir(source)
            .status();
        assert!(build.unwrap().success(), "the hostile plugin can't be built");
        std::fs::read(target.join("wasm32-unknown-unknown/release/hostile.wasm")).unwrap()
    })
}

/// In a release build, a function is looked at when it is first called, as in the `kr` that people have.
pub fn code() -> Arc<Code> {
    static CHECKED: OnceLock<Arc<Code>> = OnceLock::new();
    let read = if cfg!(debug_assertions) { Code::new } else { Code::quick };
    CHECKED.get_or_init(|| Arc::new(read(module()).unwrap())).clone()
}

/// What the host heard.
#[derive(Debug)]
pub enum Heard {
    /// What the plugin told by itself, with bytes.
    Told(String, Vec<u8>),
    /// The answer to one of its requests.
    Reply(u64, Reply, Vec<u8>),
    Want(u64, Box<Want>, Vec<u8>),
    Cancelled(u64),
    Log(Level, String),
    Down(Down),
}

/// What the plugin saved last, and requests that wait for the test.
#[derive(Default)]
pub struct Kept {
    pub saved: Mutex<Vec<u8>>,
    pub asked: Mutex<Vec<Asked>>,
    /// What person 1 wished for is over.
    pub over: AtomicBool,
    /// How often the host was asked for a start.
    pub starts: AtomicU32,
}

struct Notes {
    heard: Mutex<Sender<Heard>>,
    kept: Arc<Kept>,
}

impl Notes {
    fn note(&self, heard: Heard) {
        let _ = self.heard.lock().unwrap().send(heard);
    }
}

/// The first message of a life.
pub fn start(life: u32) -> Start {
    let host = HostInfo {
        os: Os::Linux,
        version: life.to_string(),
        root: String::new(),
        program: String::new(),
        home: String::new(),
        uploads: String::new(),
        own: String::new(),
        config: Default::default(),
        off: false,
    };
    let stand_in = api::stand_in::StandIn {
        args: Vec::new(),
        folders: Default::default(),
        folder: String::new(),
        session: None,
        terminal: false,
        env: Default::default(),
        program: String::new(),
        real: String::new(),
        screen: String::new(),
        proxy: None,
        group: 0,
    };
    Start { host, role: Role::StandIn(stand_in), can: Vec::new() }
}

impl Host for Notes {
    fn start(&self, fresh: bool) -> (Start, Vec<u8>) {
        let life = self.kept.starts.fetch_add(1, Ordering::Relaxed) + 1;
        let saved = if fresh { Vec::new() } else { self.kept.saved.lock().unwrap().clone() };
        (start(life), saved)
    }

    fn want(&self, asked: Asked, want: Want, tail: Vec<u8>) {
        let Want::Written { start } = want else {
            let id = asked.id();
            self.kept.asked.lock().unwrap().push(asked);
            return self.note(Heard::Want(id, Box::new(want), tail));
        };
        match start.strip_prefix("reply ") {
            Some(id) => {
                let (reply, tail) = api::unpack::<Reply>(&tail).unwrap();
                self.note(Heard::Reply(id.parse().unwrap(), reply, tail.to_vec()));
            }
            None => self.note(Heard::Told(start, tail)),
        }
        asked.done();
    }

    fn cancelled(&self, id: u64) {
        self.note(Heard::Cancelled(id));
    }

    fn lasts(&self, on: &On) -> bool {
        *on == On::Person { person: 1 } && !self.kept.over.load(Ordering::Relaxed)
    }

    fn log(&self, level: Level, line: String) {
        // A test that holds this holds up the plugin, which has nothing open then.
        drop(self.kept.asked.lock().unwrap());
        self.note(Heard::Log(level, line));
    }

    fn down(&self, down: Down) {
        self.note(Heard::Down(down));
    }
}

/// The hostile plugin as it runs.
pub struct Plugin {
    pub instance: Option<Instance>,
    heard: Receiver<Heard>,
    pub kept: Arc<Kept>,
    pub folder: PathBuf,
}

/// Limits that a test doesn't have to wait for.
pub fn limits() -> Limits {
    const AGAIN: [Duration; 3] =
        [Duration::from_millis(50), Duration::from_millis(100), Duration::from_millis(200)];
    Limits { work: 300_000_000, open: 1024, again: &AGAIN, ..Limits::default() }
}

/// A new folder for one test.
pub fn folder(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tests").join(name);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(folder.join("theirs")).unwrap();
    folder.canonicalize().unwrap()
}

/// It may read `theirs` in this folder, and write into `own`.
pub fn may(folder: &Path) -> May {
    May {
        read: vec![folder.join("theirs")].into(),
        own: folder.join("own"),
        elsewhere: |path| path.starts_with("/net"),
        run: None,
        http: None,
    }
}

impl Plugin {
    /// It may read the folder `theirs` in a folder of its own.
    pub fn start(name: &str, limits: Limits) -> Plugin {
        Plugin::with(name, limits, |_| {}, Arc::default())
    }

    pub fn with(
        name: &str,
        limits: Limits,
        change: impl FnOnce(&mut May),
        kept: Arc<Kept>,
    ) -> Plugin {
        let folder = folder(name);
        let mut may = may(&folder);
        change(&mut may);
        Plugin::of(name, code(), limits, may, kept, folder)
    }

    pub fn of(
        name: &str,
        code: Arc<Code>,
        limits: Limits,
        may: May,
        kept: Arc<Kept>,
        folder: PathBuf,
    ) -> Plugin {
        let plugin = Plugin::early(name, code, limits, may, kept, folder);
        plugin.told("start 1");
        plugin
    }

    /// It may not have started yet.
    pub fn early(
        name: &str,
        code: Arc<Code>,
        limits: Limits,
        may: May,
        kept: Arc<Kept>,
        folder: PathBuf,
    ) -> Plugin {
        Plugin::on(runtime(), name, code, limits, may, kept, folder)
    }

    pub fn on(
        runtime: tokio::runtime::Handle,
        name: &str,
        code: Arc<Code>,
        limits: Limits,
        may: May,
        kept: Arc<Kept>,
        folder: PathBuf,
    ) -> Plugin {
        let (heard, hears) = mpsc::channel();
        let notes = Notes { heard: Mutex::new(heard), kept: kept.clone() };
        let instance = Instance::new(name, code, limits, may, runtime, notes).unwrap();
        Plugin { instance: Some(instance), heard: hears, kept, folder }
    }

    /// The next thing that this finds something in.
    pub fn hear<T>(&self, what: &str, mut find: impl FnMut(&Heard) -> Option<T>) -> T {
        let mut others = Vec::new();
        loop {
            match self.heard.recv_timeout(LONG) {
                Ok(heard) => match find(&heard) {
                    Some(found) => return found,
                    None => others.push(heard),
                },
                Err(_) => panic!("{what} didn't come, but {others:?}"),
            }
        }
    }

    pub fn told(&self, what: &str) -> Vec<u8> {
        self.hear(what, |heard| match heard {
            Heard::Told(told, tail) if told == what => Some(tail.clone()),
            _ => None,
        })
    }

    pub fn down(&self) -> Down {
        self.hear("its end", |heard| match heard {
            Heard::Down(down) => Some(down.clone()),
            _ => None,
        })
    }

    /// Has it do one of its faults.
    pub fn fault(&self, name: &str, tail: &[u8]) {
        assert!(self.told_fault(name, tail));
    }

    pub fn told_fault(&self, name: &str, tail: &[u8]) -> bool {
        let hook = Hook {
            id: String::new(),
            name: name.to_owned(),
            pid: 0,
            env: Default::default(),
            since: 0,
            waits: false,
        };
        self.instance.as_ref().unwrap().tell(&Event::Hook(hook), tail)
    }

    pub fn tell(&self, event: &Event) {
        self.instance.as_ref().unwrap().tell(event, &[]);
    }

    /// Has it ask for something.
    pub fn ask(&self, want: Want, tail: &[u8]) {
        self.fault("ask", &api::pack(&want, tail).unwrap());
    }

    /// Has it ask, and waits for the answer.
    pub fn get(&self, want: Want, tail: &[u8]) -> (Reply, Vec<u8>) {
        self.ask(want, tail);
        self.reply()
    }

    pub fn reply(&self) -> (Reply, Vec<u8>) {
        self.hear("an answer", |heard| match heard {
            Heard::Reply(_, reply, tail) => Some((reply.clone(), tail.clone())),
            _ => None,
        })
    }

    /// Whether it asks the host for something in this time.
    pub fn wants(&self, within: Duration) -> bool {
        let until = Instant::now() + within;
        loop {
            match self.heard.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Heard::Want(..)) => return true,
                Ok(Heard::Down(down)) => panic!("{down:?}"),
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }

    /// The path of a file that it may read.
    pub fn theirs(&self, name: &str) -> String {
        self.folder.join("theirs").join(name).to_str().unwrap().to_owned()
    }
}

pub fn failed(reply: &Reply) -> Error {
    match reply {
        Reply::Failed { error, .. } => *error,
        other => panic!("{other:?} is no failure"),
    }
}

pub fn stream(reply: &Reply) -> u64 {
    match reply {
        Reply::Stream { stream, .. } => *stream,
        other => panic!("{other:?} is no stream"),
    }
}

pub fn next(plugin: &Plugin, of: u64, most: u32, lines: bool) -> (Piece, String) {
    match plugin.get(Want::Next { of, most, lines, now: false }, &[]) {
        (Reply::Piece(piece), bytes) => (piece, String::from_utf8(bytes).unwrap()),
        (other, _) => panic!("{other:?} is no piece"),
    }
}

/// All that comes until the end, and the exit code.
pub fn all(plugin: &Plugin, of: u64) -> (String, Option<i32>) {
    let mut text = String::new();
    loop {
        let (piece, more) = next(plugin, of, 1 << 20, false);
        text += &more;
        if piece.over {
            return (text, piece.exit);
        }
    }
}

pub fn runtime() -> tokio::runtime::Handle {
    static RUNS: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNS.get_or_init(|| tokio::runtime::Runtime::new().unwrap()).handle().clone()
}

/// A client for this computer, for a program that serves these ports.
pub fn local(serves: impl Fn(u16) -> bool + Send + Sync + 'static) -> Local {
    local_at(move |at| serves(at.port()))
}

pub fn local_at(serves: impl Fn(SocketAddr) -> bool + Send + Sync + 'static) -> Local {
    // It is never used, but no client can be made without one.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let builder =
        || Some(reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()));
    Local::new(builder, serves)
}
