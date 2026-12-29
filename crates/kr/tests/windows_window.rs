// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal app made of a pseudoconsole, with a shell in it where somebody types `kr`: the
//! window's raw console, the session, and the console as it is left behind.

#![cfg(windows)]

// Only part of what the phone tests use is needed here.
#[allow(dead_code)]
mod machine;

use kr_hold::windows::conpty::Pseudoconsole;
use kr_wire::TermSize;
use machine::{Machine, SOON, read, write};
use serde_json::json;
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Instant;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};

/// What a terminal app holds: the other side of a console.
struct Terminal {
    console: Pseudoconsole,
    keyboard: File,
    output: mpsc::Receiver<Vec<u8>>,
    seen: Vec<u8>,
    /// How much of what was seen has been matched.
    matched: usize,
    shell: OwnedHandle,
}

impl Terminal {
    /// `cmd` in a console, with `KR_HOME` set for whatever is typed into it.
    fn open(home: &std::path::Path) -> Terminal {
        let size = TermSize { cols: 90, rows: 30 };
        let (console, keyboard, mut screen) = Pseudoconsole::open(home, size).unwrap();
        let mut env: Vec<(OsString, OsString)> =
            std::env::vars_os().filter(|(name, _)| name != "KR_SESSION").collect();
        env.push(("KR_HOME".into(), home.join(".kalareach").into()));
        let cmd = PathBuf::from(std::env::var_os("ComSpec").unwrap());
        let (shell, _) = console.spawn(&cmd, &["/d".as_ref()], &env, home).unwrap();
        let (tell, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = [0; 4096];
            while let Ok(length @ 1..) = screen.read(&mut bytes) {
                if tell.send(bytes[..length].to_vec()).is_err() {
                    break;
                }
            }
        });
        Terminal { console, keyboard, output, seen: Vec::new(), matched: 0, shell }
    }

    fn type_in(&mut self, text: &str) {
        self.keyboard.write_all(text.as_bytes()).unwrap();
    }

    /// The text without escape sequences and spaces.
    fn text(&self) -> String {
        let all = String::from_utf8_lossy(&self.seen);
        let mut text = String::new();
        let mut chars = all.chars();
        while let Some(c) = chars.next() {
            match c {
                '\x1b' => match chars.next() {
                    Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                    Some(']') => while chars.next().is_some_and(|c| c != '\x07' && c != '\x1b') {},
                    _ => {}
                },
                ' ' | '\r' | '\n' => {}
                c => text.push(c),
            }
        }
        text
    }

    /// Waits until this shows up after what was matched before.
    fn until(&mut self, wanted: &str) {
        let start = Instant::now();
        loop {
            let text = self.text();
            if let Some(at) = text.get(self.matched..).and_then(|rest| rest.find(wanted)) {
                self.matched += at + wanted.len();
                return;
            }
            let left = SOON.checked_sub(start.elapsed());
            let left = left.unwrap_or_else(|| panic!("no {wanted:?} in {text:?}"));
            if let Ok(bytes) = self.output.recv_timeout(left) {
                self.seen.extend(bytes);
            }
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.console.close();
        // SAFETY: a handle that lives.
        unsafe {
            if WaitForSingleObject(self.shell.as_raw_handle(), 3000) != WAIT_OBJECT_0 {
                TerminateProcess(self.shell.as_raw_handle(), 1);
            }
        }
    }
}

/// The sessions as `kr main` lists them.
fn sessions(machine: &Machine) -> Vec<String> {
    let mut socket = machine.socket();
    write(&mut socket, &json!({"to": "status"}));
    let status = read(&mut socket).unwrap();
    let sessions = status["status"]["sessions"].as_array().unwrap();
    sessions.iter().map(|session| session["session"]["id"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn kr_typed_in_a_console_shows_a_session_and_gives_the_console_back() {
    // With `kr main` there already, `kr` doesn't start one that would stay behind.
    let machine = Machine::start();
    let kr = env!("CARGO_BIN_EXE_kr");
    let mut terminal = Terminal::open(&machine.home);
    terminal.until(">");
    terminal.type_in("chcp 437\r");
    terminal.until("437");
    terminal.type_in(&format!("\"{kr}\"\r"));
    // A shell of the same kind as the one that `kr` was typed into, inside a session.
    terminal.type_in("set KR_SESSION\r");
    terminal.until("KR_SESSION=");
    assert_eq!(sessions(&machine).len(), 1);
    terminal.type_in("set PROMPT=inside$G\r");
    terminal.until("inside>");

    // Arithmetic, so that the typed line doesn't hold the answer.
    terminal.type_in("set /a 4321*1000+1\r");
    terminal.until("4321001");
    // Letters that a code page would lose, typed and shown.
    terminal.type_in("echo h\u{e9}-\u{20ac}-\u{65e5}-\u{1d518}-%KR_NONE%done\r");
    terminal.until("h\u{e9}-\u{20ac}-\u{65e5}-\u{1d518}-%KR_NONE%done");

    // Ctrl-C reaches the program in the session, and the window stays.
    terminal.type_in("ping -n 100 127.0.0.1\r");
    terminal.until("TTL=");
    terminal.type_in("\x03");
    terminal.type_in("set /a 7*1000+2\r");
    terminal.until("7002");

    // The session takes the window's new size with what is typed.
    terminal.console.resize(TermSize { cols: 101, rows: 33 });
    std::thread::sleep(std::time::Duration::from_secs(1));
    terminal.type_in("mode con\r");
    terminal.until("Columns:101");

    // Typed again inside, it says what runs instead of starting a session in a session.
    terminal.type_in(&format!("\"{kr}\"\r"));
    terminal.until("kr");
    terminal.type_in("set /a 8*1000+3\r");
    terminal.until("8003");
    assert_eq!(sessions(&machine).len(), 1);

    // The end of the session gives the console back as it was, code page and all.
    terminal.type_in("exit\r");
    // The prompt of the shell outside, which shows the folder.
    let folder = machine.home.file_name().unwrap().to_string_lossy().into_owned();
    terminal.until(&format!("{folder}>"));
    terminal.type_in("set KR_SESSION\r");
    terminal.until("KR_SESSIONnotdefined");
    terminal.type_in("chcp\r");
    terminal.until("437");
}

#[test]
fn a_session_outlives_its_window_and_opens_in_another() {
    let machine = Machine::start();
    let kr = env!("CARGO_BIN_EXE_kr");
    let mut first = Terminal::open(&machine.home);
    first.until(">");
    first.type_in(&format!("\"{kr}\"\r"));
    first.type_in("set /a 6*1000+4\r");
    first.until("6004");
    let session = sessions(&machine).pop().unwrap();
    // The window is closed, as by its close button.
    drop(first);
    std::thread::sleep(std::time::Duration::from_secs(5));
    assert_eq!(sessions(&machine), std::slice::from_ref(&session));

    let mut second = Terminal::open(&machine.home);
    second.until(">");
    second.type_in(&format!("\"{kr}\" window {session}\r"));
    // What was on the screen is there again, and the shell goes on.
    second.until("6004");
    second.type_in("set /a 9*1000+5\r");
    second.until("9005");
    second.type_in("exit\r");
    let start = Instant::now();
    while !sessions(&machine).is_empty() {
        assert!(start.elapsed() < SOON, "the session didn't end");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
