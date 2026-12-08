//! `kr-open-link`, the program a session's `BROWSER` names, run as a program.
//!
//! Every case starts a copy of the program with an environment of its own: a home folder that is
//! empty, so no session is there to reach, and a search path that holds nothing but stand-ins for
//! the platform's openers, which record any call and open nothing. No address here is a real one
//! and no browser is started. A case ends its own child if the child outlives the case's bound.

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// How long a case waits for the program, which gives up by itself after five seconds.
const BOUND: Duration = Duration::from_secs(30);

/// Writes an opener that records its call in `calls` and does nothing else.
fn stand_in_opener(bin: &Path, name: &str, calls: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let program = bin.join(name);
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"{name} called\" >> '{}'\n",
            calls.display()
        ),
    )
    .expect("a stand-in opener");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("an executable stand-in");
}

/// Runs the program on `arguments` and returns how it ended, and whether it had to be ended.
fn run(arguments: &[&str], home: &Path, bin: &Path) -> (Output, bool) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_kr-open-link"))
        .args(arguments)
        .env_clear()
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("PATH", bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the program starts");
    let started = Instant::now();
    let mut ended_by_the_case = false;
    loop {
        if child.try_wait().expect("the child can be asked").is_some() {
            break;
        }
        if started.elapsed() > BOUND {
            // The case's own child, by the handle the case holds: nothing else is touched.
            child.kill().expect("the case's own child ends");
            ended_by_the_case = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    (
        child.wait_with_output().expect("the child's output"),
        ended_by_the_case,
    )
}

/// The folders a case runs in: a home with nothing in it, a search path of stand-ins, and the file
/// their calls are recorded in.
fn world() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let root = tempfile::tempdir().expect("a folder for the case");
    let home = root.path().join("home");
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&home).expect("a home");
    std::fs::create_dir_all(&bin).expect("a search path");
    let calls = root.path().join("calls");
    for name in ["open", "xdg-open", "sensible-browser"] {
        stand_in_opener(&bin, name, &calls);
    }
    (root, home.clone(), bin)
}

/// The program always ends with a failing status, writes nothing, and opens nothing, whether the
/// address is one the host takes or not, and wherever it is run: outside any session it has nowhere
/// to offer the address, and a program that asked for a browser is left to its own route.
#[test]
fn the_program_fails_silently_and_opens_no_browser_whatever_it_is_given() {
    let (root, home, bin) = world();
    let over_long = format!("https://example.test/{}", "a".repeat(2_048));
    for address in [
        "https://example.test/sign-in",
        "http://example.test/",
        "https://user:secret@example.test/",
        "https://example.test/a b",
        over_long.as_str(),
        "",
    ] {
        let (output, ended_by_the_case) = run(&[address], &home, &bin);
        assert!(!ended_by_the_case, "{address:?} was not answered in time");
        assert_eq!(output.status.code(), Some(1), "{address:?}");
        assert!(
            output.stdout.is_empty(),
            "{address:?} wrote to standard output"
        );
        assert!(
            output.stderr.is_empty(),
            "{address:?} wrote to standard error"
        );
    }
    let (output, ended_by_the_case) = run(&[], &home, &bin);
    assert!(!ended_by_the_case);
    assert_eq!(output.status.code(), Some(1), "no address");
    assert!(
        !root.path().join("calls").exists(),
        "an opener of the platform was called"
    );
}
