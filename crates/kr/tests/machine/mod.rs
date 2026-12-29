// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A real `kr main` with a home folder of its own, for the tests that a phone runs against it.

use kr_net::Code;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const SOON: Duration = Duration::from_secs(20);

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

    pub fn restart(&mut self) {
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
    pub fn socket(&self) -> UnixStream {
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
    pub fn show_code(&self) -> (UnixStream, Code) {
        let mut socket = self.socket();
        write(&mut socket, &json!({"to": "pair"}));
        loop {
            let news = read(&mut socket).expect("news about the code")["news"].clone();
            if news["news"] == "code" {
                return (socket, Code::read(news["code"].as_str().unwrap()).unwrap());
            }
        }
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

pub fn write(socket: &mut UnixStream, value: &Value) {
    socket.write_all(&kr_wire::frame(value)).unwrap();
}

pub fn read(socket: &mut UnixStream) -> Option<Value> {
    let mut len = [0; 4];
    socket.read_exact(&mut len).ok()?;
    let mut json = vec![0; u32::from_be_bytes(len) as usize];
    socket.read_exact(&mut json).ok()?;
    serde_json::from_slice(&json).ok()
}
