// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A terminal app made of a pseudoconsole, with a program in it that somebody types into.

use crate::machine::{Machine, SOON, read, write};
use kr_hold::windows::conpty::Pseudoconsole;
use kr_wire::TermSize;
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Instant;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
};

/// What a terminal app holds: the other side of a console.
pub struct Terminal {
    pub console: Pseudoconsole,
    keyboard: File,
    output: mpsc::Receiver<Vec<u8>>,
    pub seen: Vec<u8>,
    /// How much of what was seen has been matched.
    matched: usize,
    shell: OwnedHandle,
}

impl Terminal {
    /// A program in a console, with `KR_HOME` set for whatever is typed into it, and nothing
    /// that says it runs in an editor or in a session.
    pub fn open(home: &Path, program: &Path, args: &[&str]) -> Terminal {
        let size = TermSize { cols: 90, rows: 30 };
        let (console, keyboard, mut screen) = Pseudoconsole::open(home, size).unwrap();
        let theirs = [
            "KR_SESSION",
            "KR_OFF",
            "TERM",
            "TERM_PROGRAM",
            "TERMINAL_EMULATOR",
            "ZED_TERM",
            "VSAPPIDNAME",
        ];
        let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(name, _)| !theirs.iter().any(|one| name.eq_ignore_ascii_case(one)))
            .collect();
        env.push(("KR_HOME".into(), home.join(".kalareach").into()));
        // Where Git Bash has its start files.
        env.push(("HOME".into(), home.into()));
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let (shell, _) = console.spawn(program, &args, &env, home).unwrap();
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

    pub fn type_in(&mut self, text: &str) {
        self.keyboard.write_all(text.as_bytes()).unwrap();
    }

    /// The text without escape sequences and spaces.
    pub fn text(&self) -> String {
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
    pub fn until(&mut self, wanted: &str) {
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

impl Terminal {
    /// Waits for the program to end by itself, and says how it did.
    pub fn ended(&mut self) -> u32 {
        let start = Instant::now();
        let mut code = 0;
        // SAFETY: a handle that lives, and a pointer to the code.
        unsafe {
            while WaitForSingleObject(self.shell.as_raw_handle(), 50) != WAIT_OBJECT_0 {
                assert!(start.elapsed() < SOON, "the window stayed open: {:?}", self.text());
                while let Ok(bytes) = self.output.try_recv() {
                    self.seen.extend(bytes);
                }
            }
            GetExitCodeProcess(self.shell.as_raw_handle(), &mut code);
        }
        code
    }
}

pub fn cmd() -> PathBuf {
    PathBuf::from(std::env::var_os("ComSpec").unwrap())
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
pub fn sessions(machine: &Machine) -> Vec<String> {
    let of = |session: &Value| session["session"]["id"].as_str().unwrap().to_owned();
    status(machine).iter().map(of).collect()
}

/// What the phone calls it.
pub fn title(machine: &Machine, id: &str) -> String {
    let all = status(machine);
    let session = all.iter().find(|session| session["session"]["id"] == id).expect("the session");
    session["session"]["title"].as_str().unwrap().to_owned()
}

fn status(machine: &Machine) -> Vec<Value> {
    let mut socket = machine.socket();
    write(&mut socket, &json!({"to": "status"}));
    read(&mut socket).unwrap()["status"]["sessions"].as_array().unwrap().clone()
}
