// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin starts. These tests have a process of their own, because one of them changes its
//! environment.

mod support;

use kr_engine::api::{Error, Reply, Run, Want};
use kr_engine::{Program, Settings};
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

/// Leaves something behind that nobody can end with it, and that prints on for 20 seconds.
const LEAVES: &str = "perl -MPOSIX -e 'POSIX::setsid(); $| = 1; for (1 .. 400) { print \"x\"; \
                      select(undef, undef, undef, 0.05) }' & sleep 1; echo done";

/// Leaves a file behind in its folder.
#[cfg(unix)]
const MARKS: &str = "touch started";
#[cfg(windows)]
const MARKS: &str = "New-Item started";

fn shell(plugin: &str) -> Plugin {
    shell_with(plugin, Settings::default())
}

fn shell_with(plugin: &str, set: Settings) -> Plugin {
    let run = |may: &mut kr_engine::May| {
        let (path, before): (_, &[&str]) = if cfg!(windows) {
            ("powershell.exe", &["-NoProfile", "-NonInteractive", "-Command"])
        } else {
            ("/bin/sh", &["-c", "eval \"$1\"", "sh"])
        };
        may.run = Some(Program {
            path: path.into(),
            before: before.iter().map(Into::into).collect(),
            set,
            lines: [SHORT, LONG, LEAVES, MARKS].map(|line| vec![line.into()]).to_vec(),
        });
        may.elsewhere = |path| {
            // A disk that hardly answers any more.
            if path.ends_with("slow") {
                std::thread::sleep(Duration::from_secs(13));
            }
            false
        };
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

/// The host hears of some only from a hook, long after the plugin has started.
#[test]
fn a_setting_that_comes_later_is_there_for_the_next_start() {
    let set = Settings::default();
    let plugin = shell_with("settings", set.clone());
    let run = || {
        let run = Run { args: vec![SHORT.into()], folder: plugin.theirs(""), ..Run::default() };
        all(&plugin, stream(&plugin.get(Want::Run(run), b"").0)).0.trim().to_owned()
    };
    assert!(!run().ends_with("-later"));
    set.lock().unwrap().insert("KR_B".into(), "later".into());
    assert!(run().ends_with("-later"));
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

/// What it writes there could be settings of its program, which then does more for it than the lines
/// that it may start.
#[test]
fn a_program_isnt_started_where_its_plugin_can_write() {
    let plugin = shell("own-folder");
    assert!(matches!(plugin.get(Want::Write { name: "a".into() }, b"").0, Reply::Done));
    let own = plugin.folder.join("own");
    let mut folders = vec![own.clone()];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&own, plugin.theirs("link")).unwrap();
        folders.push(plugin.theirs("link").into());
    }
    if cfg!(any(windows, target_os = "macos")) {
        folders.push(own.with_file_name("OWN"));
    }
    for folder in folders {
        let folder = folder.to_str().unwrap().to_owned();
        let run = Run { args: vec![MARKS.into()], folder: folder.clone(), ..Run::default() };
        assert_eq!(failed(&plugin.get(Want::Run(run), &[]).0), Error::NotAllowed, "{folder}");
    }
    assert!(!own.join("started").exists());
}

#[cfg(unix)]
#[test]
fn a_program_is_over_also_if_it_leaves_something_behind_that_goes_on() {
    let plugin = shell("leaves");
    let run = || {
        let run = Run { args: vec![LEAVES.into()], folder: plugin.theirs(""), ..Run::default() };
        stream(&plugin.get(Want::Run(run), &[]).0)
    };
    let since = Instant::now();
    let (text, exit) = all(&plugin, run());
    assert!(text.contains("done") && exit == Some(0), "{text:?} {exit:?}");
    // And if it is only asked what is there now.
    let of = run();
    while let (Reply::Piece(piece), _) =
        plugin.get(Want::Next { of, most: 100, lines: false, now: true }, &[])
        && !piece.over
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(since.elapsed() < Duration::from_secs(18), "{:?}", since.elapsed());
}

#[test]
fn a_disk_that_hangs_starts_nothing_later_and_holds_up_no_one_for_long() {
    let plugin = shell("hangs");
    let run = |folder: String| Run { args: vec![MARKS.into()], folder, ..Run::default() };
    let slow = plugin.theirs("slow");
    std::fs::create_dir(&slow).unwrap();
    // It works where the disk answers.
    let of = stream(&plugin.get(Want::Run(run(plugin.theirs(""))), &[]).0);
    all(&plugin, of);
    assert!(std::fs::exists(plugin.theirs("started")).unwrap());

    let since = Instant::now();
    plugin.ask(Want::Run(run(slow.clone())), &[]);
    // All other places for a look are taken too, and one more waits.
    for _ in 0..15 {
        plugin.ask(Want::Look { path: slow.clone() }, &[]);
    }
    plugin.ask(Want::Look { path: plugin.theirs("") }, &[]);
    for _ in 0..17 {
        assert_eq!(failed(&plugin.reply().0), Error::TimedOut);
    }
    assert!((9..13).contains(&since.elapsed().as_secs()), "{:?}", since.elapsed());
    std::thread::sleep(Duration::from_secs(16).saturating_sub(since.elapsed()));
    assert!(!std::fs::exists(plugin.folder.join("theirs/slow/started")).unwrap());
    // And then there is room again.
    assert!(matches!(
        plugin.get(Want::Look { path: plugin.theirs("") }, &[]).0,
        Reply::File { .. }
    ));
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
