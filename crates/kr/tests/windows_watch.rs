// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr main --watch`, as Windows runs it at logon: a main process that dies comes back, and one
//! that is asked to end takes the watcher with it.

#![cfg(windows)]

// Only part of what the phone tests use is needed here.
#[allow(dead_code)]
mod machine;

use kr_hold::windows::{console, pipe, sys};
use machine::{SOON, Socket, kr, read};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::Threading::{
    EVENT_MODIFY_STATE, OpenEventW, OpenProcess, PROCESS_TERMINATE, SetEvent, TerminateProcess,
};

/// The main process that runs under `watcher`, once it greets.
fn main_of(watcher: u32, socket: &Path, not: u32) -> u32 {
    let start = Instant::now();
    loop {
        let child = console::processes()
            .into_iter()
            .find(|(pid, (parent, name))| *parent == watcher && *pid != not && name == "kr.exe")
            .map(|(pid, _)| pid);
        if let Some(child) = child
            && let Ok(mut stream) = Socket::connect(socket)
        {
            stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
            if read(&mut stream).is_some() {
                return child;
            }
        }
        assert!(start.elapsed() < SOON, "no main process");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_main_process_that_dies_comes_back_and_the_watcher_ends_with_it() {
    let home = std::env::temp_dir().join(format!("kr-watch-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let socket = home.join(".kalareach").join("run").join("main");
    let mut watcher = kr(&home)
        .args(["main", "--watch"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let first = main_of(watcher.id(), &socket, 0);
    // SAFETY: the handle is closed after use.
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE, 0, first);
        assert_ne!(TerminateProcess(process, 1), 0);
        CloseHandle(process);
    }
    let second = main_of(watcher.id(), &socket, first);

    let number = pipe::number(&socket).unwrap();
    let name = sys::wide(format!(r"Global\kalareach-{second}{number}-stop"));
    // SAFETY: a name that ends in NUL, and the handle is closed after use.
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        assert!(!event.is_null(), "kr main doesn't listen for being asked to stop");
        SetEvent(event);
        CloseHandle(event);
    }
    let start = Instant::now();
    let status = loop {
        if let Some(status) = watcher.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > SOON {
            let _ = watcher.kill();
            panic!("the watcher didn't end");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());
    let _ = std::fs::remove_dir_all(&home);
}
