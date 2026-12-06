//! A session worker stops, before it connects to anything, when its security library cannot start.
//!
//! The test build of the worker fails its start when `KR_TEST_CRYPTO_DOWN` names the file it runs
//! from, so a case fails one worker and no other. Each case runs the real program in a home of its
//! own, against a rendezvous of its own, and compares what it printed with the words themselves.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kr_ipc::testing::PrivateTempDir;

/// The variable that names the program image whose start fails.
const DOWN: &str = "KR_TEST_CRYPTO_DOWN";

/// What the person is told, for a worker that a session starts and a person never starts by hand.
const SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can create the session again; if this message comes back, get help at reach.kala.to/support.";

/// The line under it.
const DETAIL: &str = "libsodium could not initialise (sodium_init returned -1)";

/// What the worker writes on standard error: the sentence, then the detail, each behind the
/// program's name.
fn two_lines() -> String {
    format!("kr-worker: {SENTENCE}\nkr-worker: detail: {DETAIL}\n")
}

/// The rendezvous a worker connects to: it takes each connection and ends it at once, and counts
/// them, so a worker that connected is seen and a worker that waits for an answer is not held.
struct Rendezvous {
    connections: Arc<AtomicUsize>,
}

impl Rendezvous {
    fn open(path: &Path) -> Self {
        let listener = UnixListener::bind(path).expect("the rendezvous socket");
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connections);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stream.is_err() {
                    return;
                }
                counted.fetch_add(1, Ordering::SeqCst);
            }
        });
        Self { connections }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

/// One worker's folders: a home, the rendezvous socket, and the two directories a worker is told.
struct Folders {
    rendezvous: PathBuf,
    runtime_dir: PathBuf,
    state_dir: PathBuf,
    /// Declared last: the folders go after everything that works in them.
    home: PrivateTempDir,
}

impl Folders {
    fn new() -> Self {
        let home = PrivateTempDir::create();
        let runtime_dir = home.path().join("run");
        let state_dir = home.path().join("state");
        // A worker refuses a directory that is not its owner's alone.
        for folder in [&runtime_dir, &state_dir] {
            std::fs::create_dir(folder).expect("a directory");
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
                .expect("a directory for its owner alone");
        }
        let rendezvous = home.path().join("rv");
        Self {
            rendezvous,
            runtime_dir,
            state_dir,
            home,
        }
    }

    /// The seven arguments a worker needs to start.
    fn arguments(&self) -> Vec<String> {
        [
            (
                "--reservation",
                "00000000-0000-4000-8000-000000000001".to_owned(),
            ),
            (
                "--session",
                "00000000-0000-4000-8000-000000000002".to_owned(),
            ),
            (
                "--environment",
                "00000000-0000-4000-8000-000000000003".to_owned(),
            ),
            ("--display", "7".to_owned()),
            ("--rendezvous", self.rendezvous.display().to_string()),
            ("--runtime-dir", self.runtime_dir.display().to_string()),
            ("--state-dir", self.state_dir.display().to_string()),
        ]
        .into_iter()
        .flat_map(|(flag, value)| [flag.to_owned(), value])
        .collect()
    }

    /// Everything under the runtime and state directories, as paths, for a before and an after.
    fn listing(&self) -> Vec<PathBuf> {
        fn walk(folder: &Path, into: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(folder).expect("a folder") {
                let path = entry.expect("an entry").path();
                into.push(path.clone());
                if path.is_dir() {
                    walk(&path, into);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.runtime_dir, &mut found);
        walk(&self.state_dir, &mut found);
        found.sort();
        found
    }

    /// Runs the real worker with `arguments`, in this home and with the plain search path, and with
    /// its start failed when `down` is set.
    fn run(&self, arguments: &[String], down: bool) -> Output {
        let program = PathBuf::from(env!("CARGO_BIN_EXE_kr-worker"));
        let mut command = Command::new(&program);
        command
            .args(arguments)
            .current_dir(self.home.path())
            .env_clear()
            .env("HOME", self.home.path())
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if down {
            let image = std::fs::canonicalize(&program).expect("the worker's own file");
            command.env(DOWN, image);
        }
        let child = command.spawn().expect("the worker starts");
        finish_within(child, Duration::from_secs(120))
    }
}

/// Waits for `child` to end and returns what it printed; a child that has not ended within `limit`
/// is ended and the case fails. What it prints is read while it runs, so a program that writes more
/// than a pipe holds is not held.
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
        if let Some(status) = child.try_wait().expect("the worker's status") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the worker did not end within {} seconds", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    Output {
        status,
        stdout: stdout.join().expect("what the worker printed"),
        stderr: stderr
            .join()
            .expect("what the worker printed to standard error"),
    }
}

/// What a worker printed, for a failure's message.
fn said(output: &Output) -> String {
    format!(
        "status {:?}, standard output {:?}, standard error {:?}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A worker whose library cannot start says why and ends with status 69.
#[test]
fn a_worker_whose_library_cannot_start_stops_with_status_69_and_says_why() {
    let folders = Folders::new();
    let _rendezvous = Rendezvous::open(&folders.rendezvous);
    let output = folders.run(&folders.arguments(), true);
    assert_eq!(output.status.code(), Some(69), "{}", said(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        two_lines(),
        "{}",
        said(&output)
    );
    assert!(output.stdout.is_empty(), "{}", said(&output));
}

/// A worker whose library cannot start connects to nothing and makes nothing.
#[test]
fn a_worker_whose_library_cannot_start_starts_nothing() {
    let folders = Folders::new();
    let rendezvous = Rendezvous::open(&folders.rendezvous);
    let before = folders.listing();
    let output = folders.run(&folders.arguments(), true);
    assert_eq!(
        rendezvous.connections(),
        0,
        "the worker connected to its rendezvous: {}",
        said(&output)
    );
    assert_eq!(
        folders.listing(),
        before,
        "the worker made something: {}",
        said(&output)
    );
}

/// `--version`, `--help` and a missing argument are answered by the argument parser before the
/// start, and a failed start changes none of them.
#[test]
fn a_worker_answers_help_version_and_a_missing_argument_as_before_when_its_library_cannot_start() {
    let folders = Folders::new();
    let cases: [(&[&str], i32); 3] = [(&["--version"], 0), (&["--help"], 0), (&[], 2)];
    for (given, expected) in cases {
        let arguments: Vec<String> = given
            .iter()
            .map(|argument| (*argument).to_owned())
            .collect();
        let healthy = folders.run(&arguments, false);
        assert_eq!(
            healthy.status.code(),
            Some(expected),
            "healthy, {given:?}: {}",
            said(&healthy)
        );
        let down = folders.run(&arguments, true);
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

/// A worker with a healthy library goes on past its start as it always did: it says nothing of the
/// library and does not end with the library's status.
#[test]
fn a_worker_with_a_healthy_library_answers_as_before() {
    let folders = Folders::new();
    let _rendezvous = Rendezvous::open(&folders.rendezvous);
    let output = folders.run(&folders.arguments(), false);
    assert_ne!(output.status.code(), Some(69), "{}", said(&output));
    assert!(
        !String::from_utf8_lossy(&output.stderr).contains("security library"),
        "{}",
        said(&output)
    );
}
