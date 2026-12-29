// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Windows alone does around the main process: `kr main --watch`, as it runs at logon, brings
//! one that dies back and ends with one that is asked to, and a session that comes back after a
//! restart does so whoever holds its pipe's name.

#![cfg(windows)]

// Only part of what the phone tests use is needed here.
#[allow(dead_code)]
mod machine;

use kr_hold::windows::{console, pipe, sys};
use machine::{Machine, SOON, Socket, kr, read};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE};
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

/// A pipe of this name that somebody else holds: only the system may open it.
fn squat(name: String) {
    let (name, text) = (sys::wide(name), sys::wide("D:P(A;;GA;;;SY)"));
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: a text that ends in NUL, a pointer to what the call allocates, which is freed once
    // the pipe has it, and a pipe that stays until the test ends.
    unsafe {
        let made = ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        );
        assert_ne!(made, 0);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe = CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE,
            1,
            0,
            0,
            0,
            &attributes,
        );
        LocalFree(descriptor);
        assert_ne!(pipe, INVALID_HANDLE_VALUE);
    }
}

#[test]
fn a_session_comes_back_although_somebody_else_has_its_pipes_name() {
    let mut machine = Machine::start();
    let id = "0123456789abcdef";
    // The list of this start of the computer, which the first main process writes.
    let file = machine.home.join(".kalareach").join("sessions.json");
    let start = Instant::now();
    let mut list: serde_json::Value = loop {
        let read = std::fs::read(&file).ok();
        if let Some(list) = read.and_then(|json| serde_json::from_slice(&json).ok()) {
            break list;
        }
        assert!(start.elapsed() < SOON, "no list of sessions");
        std::thread::sleep(Duration::from_millis(50));
    };
    machine.restart_after(|home| {
        let folder = home.to_str().unwrap();
        list["sessions"] = serde_json::json!([
            { "id": id, "number": 1, "folder": folder, "restored": true, "start": true }
        ]);
        std::fs::write(&file, list.to_string()).unwrap();
        squat(pipe::name(&home.join(".kalareach").join("run").join("s").join(id)).unwrap());
    });
    let start = Instant::now();
    while machine.status()["sessions"][0]["session"]["id"] != id {
        assert!(start.elapsed() < SOON, "the session didn't come back: {}", machine.status());
        std::thread::sleep(Duration::from_millis(100));
    }
    // Its holder is ended here: the main process may be gone before it has passed a close on.
    let socket = machine.home.join(".kalareach").join("run").join("s").join(id);
    kr_hold::Conn::connect(&socket, "end", false).unwrap().close().unwrap();
    while socket.exists() {
        assert!(start.elapsed() < SOON, "the holder didn't leave");
        std::thread::sleep(Duration::from_millis(50));
    }
}
