// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The real `kr pair` on a terminal: the code is on the screen at once, whether KalaReach runs
//! already or not.

#![cfg(unix)]

// Only the home folder and the command are needed here.
#[allow(dead_code)]
mod machine;

use machine::Machine;
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What a person waits for the code, at most. A shared machine that runs the checks is slower
/// than any computer somebody sits at, and a code that never comes still fails there.
fn at_once() -> Duration {
    Duration::from_secs(if std::env::var_os("CI").is_some() { 10 } else { 3 })
}

#[test]
fn the_code_shows_at_once() {
    let machine = Machine::start();
    shows_the_code(&machine.home);
}

#[test]
fn the_code_shows_when_nothing_of_kr_runs_yet() {
    let home = PathBuf::from(format!("/tmp/kr-pair-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    // The system looks at a program before it runs it for the first time, which is not our time.
    assert!(machine::kr(&home).arg("--version").output().unwrap().status.success());
    shows_the_code(&home);
    // `kr pair` started a main process, which stays.
    // SAFETY: a plain system call, on the process that this test made `kr pair` start.
    unsafe { libc::kill(main_of(&home), libc::SIGTERM) };
    let _ = std::fs::remove_dir_all(&home);
}

/// The process that listens on this home's socket.
fn main_of(home: &Path) -> libc::pid_t {
    let socket = UnixStream::connect(home.join(".kalareach/run/main")).unwrap();
    #[cfg(target_os = "linux")]
    let (level, name) = (libc::SOL_SOCKET, libc::SO_PEERCRED);
    #[cfg(target_os = "macos")]
    let (level, name) = (libc::SOL_LOCAL, libc::LOCAL_PEERPID);
    // Linux fills in three numbers that begin with the process, macOS only the process.
    let mut peer: [libc::pid_t; 3] = [0; 3];
    let mut len = size_of_val(&peer) as libc::socklen_t;
    // SAFETY: the buffer is as long as said.
    let got = unsafe {
        libc::getsockopt(socket.as_raw_fd(), level, name, peer.as_mut_ptr().cast(), &raw mut len)
    };
    assert_eq!(got, 0, "{}", std::io::Error::last_os_error());
    peer[0]
}

fn shows_the_code(home: &Path) {
    let (mut screen, terminal) = pseudo_terminal();
    let mut command = machine::kr(home);
    command.arg("pair");
    command.stdin(terminal.try_clone().unwrap()).stdout(terminal.try_clone().unwrap());
    command.stderr(terminal);
    let started = Instant::now();
    let mut pair = command.spawn().unwrap();
    // The command keeps our copies of the terminal open until it is dropped.
    drop(command);
    let mut seen = Vec::new();
    let found = loop {
        if seen.windows(6).any(|part| part == b"Code: ") {
            break true;
        }
        if started.elapsed() > at_once() {
            break false;
        }
        let mut ready = libc::pollfd { fd: screen.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one entry, as said.
        if unsafe { libc::poll(&mut ready, 1, 50) } > 0 {
            let mut buffer = [0; 4096];
            match screen.read(&mut buffer) {
                Ok(n) if n > 0 => seen.extend_from_slice(&buffer[..n]),
                // Nobody is left in the terminal.
                _ => break false,
            }
        }
    };
    let _ = pair.kill();
    let _ = pair.wait();
    assert!(found, "no code within {:?}: {}", at_once(), String::from_utf8_lossy(&seen));
    eprintln!("the code showed after {:?}", started.elapsed());
}

/// The two ends: what a screen reads, and what a program writes to.
fn pseudo_terminal() -> (File, File) {
    let (mut screen, mut terminal) = (0, 0);
    let mut size = libc::winsize { ws_row: 60, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: fills in the two descriptors and reads the size.
    let opened = unsafe {
        libc::openpty(
            &mut screen,
            &mut terminal,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &raw mut size,
        )
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    for end in [screen, terminal] {
        // SAFETY: sets a flag on a descriptor of our own.
        unsafe { libc::fcntl(end, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    // SAFETY: both were just opened, and nothing else owns them.
    unsafe { (File::from_raw_fd(screen), File::from_raw_fd(terminal)) }
}
