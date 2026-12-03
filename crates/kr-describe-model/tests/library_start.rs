//! The description process stops, before it verifies a profile or loads a model, when its security
//! library cannot start.
//!
//! The test build of the process fails its start when `KR_TEST_CRYPTO_DOWN` names the file it runs
//! from, so a case fails one process and no other. Each case runs the real program in a folder of
//! its own and compares what it printed with the words themselves.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// The variable that names the program image whose start fails.
const DOWN: &str = "KR_TEST_CRYPTO_DOWN";

/// What the person is told, for a part of the host that the host starts.
const SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can start the host again; if this message comes back, get help at reach.kala.to/support.";

/// The line under it.
const DETAIL: &str = "libsodium could not initialise (sodium_init returned -1)";

/// What the process writes on standard error: the sentence, then the detail, each behind the
/// program's name.
fn two_lines() -> String {
    format!("kr-describe-inference: {SENTENCE}\nkr-describe-inference: detail: {DETAIL}\n")
}

/// Runs the real description process with `arguments`, with its input closed and its start failed
/// when `down` is set. A healthy process ends when its input ends.
fn run(arguments: &[&Path], down: bool) -> Output {
    let program = PathBuf::from(env!("CARGO_BIN_EXE_kr-describe-inference"));
    let home = tempfile::tempdir().expect("a home");
    let mut command = Command::new(&program);
    command
        .args(arguments)
        .current_dir(home.path())
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if down {
        let image = std::fs::canonicalize(&program).expect("the process's own file");
        command.env(DOWN, image);
    }
    finish_within(
        command.spawn().expect("the process starts"),
        Duration::from_secs(120),
    )
}

/// Waits for `child` to end and returns what it printed; a child that has not ended within `limit`
/// is ended and the case fails. What it prints is read while it runs.
fn finish_within(mut child: std::process::Child, limit: Duration) -> Output {
    fn drain(
        pipe: Option<impl std::io::Read + Send + 'static>,
    ) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut bytes);
            }
            bytes
        })
    }

    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait().expect("the process's status") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the process did not end within {} seconds", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Output {
        status,
        stdout: stdout.join().expect("what the process printed"),
        stderr: stderr
            .join()
            .expect("what the process printed to standard error"),
    }
}

/// What a process printed, for a failure's message.
fn said(output: &Output) -> String {
    format!(
        "status {:?}, standard output {:?}, standard error {:?}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A process whose library cannot start says why and ends with status 69, before it serves.
#[test]
fn a_description_process_whose_library_cannot_start_stops_with_status_69() {
    let runtime_dir = tempfile::tempdir().expect("a runtime directory");
    let output = run(&[Path::new("--runtime-dir"), runtime_dir.path()], true);
    assert_eq!(output.status.code(), Some(69), "{}", said(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        two_lines(),
        "{}",
        said(&output)
    );
    assert!(output.stdout.is_empty(), "{}", said(&output));
}

/// `--version` and a usage mistake are answered before the start, and a failed start changes
/// neither.
#[test]
fn a_description_process_answers_its_version_and_a_usage_mistake_as_before() {
    let cases: [(&[&Path], i32); 2] = [(&[Path::new("--version")], 0), (&[], 64)];
    for (given, expected) in cases {
        let healthy = run(given, false);
        assert_eq!(
            healthy.status.code(),
            Some(expected),
            "healthy, {given:?}: {}",
            said(&healthy)
        );
        let down = run(given, true);
        assert_eq!(
            down.status.code(),
            healthy.status.code(),
            "{given:?}: {}",
            said(&down)
        );
        assert_eq!(down.stdout, healthy.stdout, "{given:?}: {}", said(&down));
        assert_eq!(down.stderr, healthy.stderr, "{given:?}: {}", said(&down));
    }
}
