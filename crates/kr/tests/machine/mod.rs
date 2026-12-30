// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A real `kr main` with a home folder of its own, for the tests that a phone runs against it.

use kr_net::Code;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const SOON: Duration = Duration::from_secs(20);

/// What `kr main` listens on.
#[cfg(unix)]
pub type Socket = std::os::unix::net::UnixStream;
#[cfg(windows)]
pub type Socket = kr_hold::windows::pipe::Stream;

/// A home folder of its own with a `kr main` in it.
pub struct Machine {
    pub home: PathBuf,
    main: Child,
    pub sessions: Vec<String>,
}

impl Machine {
    pub fn start() -> Machine {
        static NUMBER: AtomicU64 = AtomicU64::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        // Short, because a socket's path has about 100 characters at most.
        let base = if cfg!(unix) { "/tmp".into() } else { std::env::temp_dir() };
        let home = base.join(format!("kr-phones-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let main = Self::spawn(kr(&home));
        let machine = Machine { home, main, sessions: Vec::new() };
        machine.socket();
        machine
    }

    /// One that the caller sets up: an installed `kr`, of another version for one.
    #[allow(dead_code, reason = "only the test of two versions uses it")]
    pub fn run(home: PathBuf, kr: Command) -> Machine {
        let main = Self::spawn(kr);
        let machine = Machine { home, main, sessions: Vec::new() };
        machine.socket();
        machine
    }

    fn spawn(mut kr: Command) -> Child {
        kr.arg("main")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap()
    }

    pub fn restart(&mut self) {
        self.restart_after(|_| {});
    }

    /// How long its processors have worked for the main process so far.
    #[cfg(target_os = "linux")]
    #[allow(dead_code, reason = "only the conversation tests use it")]
    pub fn worked(&self) -> Duration {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.main.id())).unwrap();
        // Behind the name, which may have spaces in it, in hundredths of a second.
        let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
        let ticks: u64 = fields[11..13].iter().map(|ticks| ticks.parse::<u64>().unwrap()).sum();
        Duration::from_millis(ticks * 10)
    }

    #[allow(dead_code, reason = "only the account tests use it")]
    pub fn turn_off(&mut self) {
        self.stop();
    }

    #[allow(dead_code, reason = "only the account tests use it")]
    pub fn turn_on(&mut self) {
        self.main = Self::spawn(kr(&self.home));
        self.socket();
    }

    /// Ends it as a crash does, without a word, and starts the next one.
    #[allow(dead_code, reason = "only the conversation tests use it")]
    pub fn kill(&mut self) {
        self.kill_and(|_| {});
    }

    /// The same, and does `between` while no main process runs.
    #[allow(dead_code, reason = "only the conversation tests use it")]
    pub fn kill_and(&mut self, between: impl FnOnce(&Path)) {
        self.main.kill().unwrap();
        self.main.wait().unwrap();
        between(&self.home);
        self.turn_on();
    }

    /// Does `between` while no main process runs.
    pub fn restart_after(&mut self, between: impl FnOnce(&Path)) {
        self.stop();
        between(&self.home);
        self.main = Self::spawn(kr(&self.home));
        self.socket();
    }

    /// Restarts with one thing set differently.
    #[allow(dead_code, reason = "only the phone tests use it")]
    pub fn restart_with(&mut self, name: &str, value: &str) {
        self.stop();
        let mut kr = kr(&self.home);
        kr.env(name, value);
        self.main = Self::spawn(kr);
        self.socket();
    }

    /// Restarts as this other `kr`.
    #[allow(dead_code, reason = "only the plugin tests use it")]
    pub fn restart_as(&mut self, other: &std::ffi::OsStr) {
        self.stop();
        let ours = kr(&self.home);
        let mut kr = Command::new(other);
        kr.env_clear();
        kr.envs(ours.get_envs().filter_map(|(name, value)| Some((name, value?))));
        self.main = Self::spawn(kr);
        self.socket();
    }

    /// Asks it to end, as an update or uninstall does.
    fn stop(&mut self) {
        #[cfg(unix)]
        // SAFETY: the id is of a child that hasn't been waited for.
        unsafe {
            libc::kill(self.main.id() as i32, libc::SIGTERM)
        };
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
            let socket = self.home.join(".kalareach").join("run").join("main");
            let number = kr_hold::windows::pipe::number(&socket).unwrap();
            let name = format!(r"Global\kalareach-{}{number}-stop", self.main.id());
            let name = kr_hold::windows::sys::wide(name);
            // SAFETY: a name that ends in NUL, and the handle is closed after use.
            unsafe {
                let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
                assert!(!event.is_null(), "kr main doesn't listen for being asked to stop");
                SetEvent(event);
                CloseHandle(event);
            }
        }
        self.main.wait().unwrap();
    }

    /// The main process's socket, once it greets.
    pub fn socket(&self) -> Socket {
        let path = self.home.join(".kalareach").join("run").join("main");
        let start = Instant::now();
        loop {
            if let Ok(mut stream) = Socket::connect(&path) {
                // A greeting comes at once. Whoever stays silent is not the main process.
                stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                if let Some(hello) = read(&mut stream) {
                    assert_eq!(hello["from"], "hello");
                    stream.set_read_timeout(Some(SOON)).unwrap();
                    return stream;
                }
            }
            assert!(start.elapsed() < SOON, "kr main didn't come up");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Shows a code, as `kr pair` does, and returns the socket that hears what happens.
    pub fn show_code(&self) -> (Socket, Code) {
        let mut socket = self.socket();
        write(&mut socket, &json!({"to": "pair"}));
        loop {
            let news = read(&mut socket).expect("news about the code")["news"].clone();
            if news["news"] == "code" {
                return (socket, Code::read(news["code"].as_str().unwrap()).unwrap());
            }
        }
    }

    /// What `kr status` hears.
    #[allow(dead_code, reason = "only the phone tests use it")]
    pub fn status(&self) -> Value {
        let mut socket = self.socket();
        write(&mut socket, &json!({"to": "status"}));
        read(&mut socket).unwrap()["status"].take()
    }

    pub fn remove(&self, pairing: &str) {
        let mut socket = self.socket();
        write(&mut socket, &json!({"to": "remove", "phone": pairing}));
        let removed = read(&mut socket).unwrap();
        assert_eq!(removed["phone"]["id"], pairing, "{removed}");
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let log = std::fs::read_to_string(self.home.join(".kalareach").join("kr.log"));
            let log = log.unwrap_or_default();
            let lines: Vec<&str> = log.lines().collect();
            eprintln!("log:\n{}", lines[lines.len().saturating_sub(30)..].join("\n"));
        }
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

/// A script that a shell's plugin brings: "marks.zsh".
#[allow(dead_code, reason = "only the tests that set up a shell by themselves use it")]
pub fn script(shell: &str, name: &str) -> &'static str {
    let mut files = kr_plugins::files(shell).iter();
    files.find(|(file, _)| file.rsplit('/').next() == Some(name)).expect("the plugin has it").1
}

/// `kr` in this home, with our own relay and server.
pub fn kr(home: &Path) -> Command {
    let local = kr_net::testing::local();
    let mut command = Command::new(env!("CARGO_BIN_EXE_kr"));
    command.env_clear();
    // Windows doesn't work without some of its own.
    #[cfg(windows)]
    for name in ["SystemRoot", "SystemDrive", "ComSpec", "TEMP", "TMP", "LOCALAPPDATA"] {
        command.envs(std::env::var_os(name).map(|value| (name, value)));
    }
    command
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("KR_HOME", home.join(".kalareach"))
        .env("KR_TEST_RELAY", &local.relay)
        .env("KR_TEST_API", &local.api);
    command
}

pub fn write(socket: &mut Socket, value: &Value) {
    socket.write_all(&kr_wire::frame(value)).unwrap();
}

pub fn read(socket: &mut Socket) -> Option<Value> {
    let mut len = [0; 4];
    socket.read_exact(&mut len).ok()?;
    let mut json = vec![0; u32::from_be_bytes(len) as usize];
    socket.read_exact(&mut json).ok()?;
    serde_json::from_slice(&json).ok()
}
