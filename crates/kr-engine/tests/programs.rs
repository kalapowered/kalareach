// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin starts. These tests have a process of their own, because one of them changes its
//! environment.

mod support;

use kr_engine::Program;
use kr_engine::api::{Error, Run, Want};
use std::time::{Duration, Instant};
use support::{Plugin, all, failed, limits, next, stream};

/// Prints its input and two variables, and ends with 7.
#[cfg(unix)]
const SHORT: &str = "cat; echo a$KR_A-$KR_B; exit 7";
#[cfg(windows)]
const SHORT: &str = "[Console]::In.ReadToEnd(); 'a' + $env:KR_A + '-' + $env:KR_B; exit 7";
/// Starts something, prints its number and waits.
#[cfg(unix)]
const LONG: &str = "sleep 300 & echo $!; wait";
#[cfg(windows)]
const LONG: &str = "$p = Start-Process ping -ArgumentList '-n 300 127.0.0.1' -WindowStyle Hidden \
                    -PassThru; $p.Id; Wait-Process $p.Id";

fn shell(plugin: &str) -> Plugin {
    let run = |may: &mut kr_engine::May| {
        let (path, before): (_, &[&str]) = if cfg!(windows) {
            ("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command"])
        } else {
            ("/bin/sh", &["-c", "eval \"$1\"", "sh"])
        };
        may.run = Some(Program {
            path: path.into(),
            before: before.iter().map(Into::into).collect(),
            lines: vec![vec![SHORT.into()], vec![LONG.into()]],
        });
    };
    Plugin::with(plugin, limits(), run, Default::default())
}

#[test]
fn it_starts_its_own_program_and_no_other() {
    // SAFETY: this process has only the tests here, and they look at it only through std.
    unsafe {
        std::env::set_var("KR_A", "secret");
        std::env::set_var("KR_B", "secret");
    }
    let plugin = shell("runs");
    let folder = plugin.theirs("");
    let run = |line: &str, within| {
        let (args, unset) = (vec![line.into()], vec!["KR_*".into()]);
        let run = Run { args, folder: folder.clone(), unset, within };
        plugin.get(Want::Run(run), b"its input\n").0
    };
    let of = stream(&run(SHORT, 0));
    let (text, exit) = all(&plugin, of);
    let lines: Vec<&str> = text.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!((lines, exit), (vec!["its input", "a-"], Some(7)));
    assert_eq!(failed(&run("rm -rf x", 0)), Error::NotAllowed);
    // It has a limit, and what it started ends with it.
    let of = stream(&run(LONG, 5000));
    let (text, exit) = all(&plugin, of);
    assert_eq!(exit, Some(137));
    gone(&text);
}

#[test]
fn a_program_ends_with_its_plugin() {
    let plugin = shell("ends");
    let run = Run { args: vec![LONG.into()], folder: plugin.theirs(""), ..Run::default() };
    let of = stream(&plugin.get(Want::Run(run), &[]).0);
    let (_, pid) = next(&plugin, of, 100, true);
    assert!(runs(pid.trim().parse().unwrap()));
    plugin.fault("panic", &[]);
    gone(&pid);
}

/// Waits until a process has ended.
fn gone(pid: &str) {
    let pid = pid.trim().parse().unwrap();
    let since = Instant::now();
    while runs(pid) {
        assert!(since.elapsed() < Duration::from_secs(20), "{pid} still runs");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn runs(pid: i32) -> bool {
    // SAFETY: takes no pointer.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(windows)]
fn runs(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    // SAFETY: the handle is closed once, right after its use.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let runs = WaitForSingleObject(process, 0) == WAIT_TIMEOUT;
        CloseHandle(process);
        runs
    }
}
