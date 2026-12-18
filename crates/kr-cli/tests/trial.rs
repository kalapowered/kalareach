//! The trial session: the `kr` of the installation is run as a child with fixed arguments, the
//! session it names is closed, and each command ends at its bound. The `kr` here is a stand-in
//! script in a folder of the case's own; no daemon, shell or terminal program is started.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kr_cli::trial::run_within;
use kr_shell_integration::host::terminal_profile::defaults::Trial;

/// Writes `script` to `program` as an executable, by a process of its own: a file this process
/// holds open for writing while another thread starts a child cannot be run until that child has
/// started its own program.
fn write_program(program: &Path, script: &str) {
    let status = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"printf '%s' "$1" > "$2" && chmod 755 "$2""#)
        .arg("write-program")
        .arg(script)
        .arg(program)
        .status()
        .expect("a shell to write the program");
    assert!(status.success(), "the program was written: {status:?}");
}

/// A folder with a stand-in `kr` that appends each call's arguments to `calls` and then runs `body`.
struct Standin {
    // Declared last: the directory goes after the files above are let go.
    calls: PathBuf,
    program: PathBuf,
    _folder: kr_ipc::testing::TempHost,
}

impl Standin {
    fn new(body: &str) -> Self {
        let folder = kr_ipc::testing::TempHost::create();
        let program = folder.root().join("kr");
        let calls = folder.root().join("calls");
        let script = format!("#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n", calls.display());
        write_program(&program, &script);
        Self {
            calls,
            program,
            _folder: folder,
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

const BOUND: Duration = Duration::from_secs(5);

/// A create that answers a session is a qualified trial, and the session is closed by its
/// identifier, after `--`, with the create's own arguments before it.
#[test]
fn a_create_that_answers_a_session_qualifies_and_the_session_is_closed() {
    let kr = Standin::new(
        r#"case "$1" in new) echo '{"ok":true,"session_id":"s-1","display_number":4}';; esac"#,
    );
    assert_eq!(run_within(&kr.program, BOUND, BOUND), Trial::Qualified);
    assert_eq!(
        kr.calls(),
        vec!["new --invisible --json", "close -- s-1"],
        "the create, then the close of the session it made"
    );
}

/// A close that fails or never ends does not take the qualification back: the shell started a
/// session, and one idle session is what `kr close --idle` closes. The close ends at its bound.
#[test]
fn a_close_that_never_ends_leaves_the_trial_qualified_and_ends_at_its_bound() {
    let kr = Standin::new(
        r#"case "$1" in new) echo '{"session_id":"s-2"}';; close) exec sleep 20;; esac"#,
    );
    let started = Instant::now();
    assert_eq!(
        run_within(&kr.program, BOUND, Duration::from_millis(300)),
        Trial::Qualified
    );
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the close was ended at its bound, not waited for: {:?}",
        started.elapsed()
    );
}

/// A create that is refused, one that prints no session, one whose answer is not a document and a
/// program that is not there are each a trial that failed, and nothing is closed.
#[test]
fn a_create_with_no_session_is_a_failed_trial_and_closes_nothing() {
    for body in [
        "exit 1",
        r#"echo '{"ok":true}'"#,
        r#"echo '{"session_id":""}'"#,
        r#"echo '{"session_id":7}'"#,
        "echo not a document",
        // A failure that still prints a session is a failure: the exit status decides.
        r#"echo '{"session_id":"s-3"}'; exit 3"#,
    ] {
        let kr = Standin::new(body);
        assert_eq!(
            run_within(&kr.program, BOUND, BOUND),
            Trial::Failed,
            "{body}"
        );
        assert_eq!(kr.calls(), vec!["new --invisible --json"], "{body}");
    }
    assert_eq!(
        run_within(Path::new("/nonexistent/kr"), BOUND, BOUND),
        Trial::Failed
    );
}

/// A create that does not end is ended at its bound, and the trial has failed. The stand-in sleeps
/// longer than the case waits, so a build with no bound fails the elapsed-time check and is not
/// waited for past it.
#[test]
fn a_create_that_never_ends_is_ended_at_its_bound() {
    let kr = Standin::new("exec sleep 20");
    let started = Instant::now();
    assert_eq!(
        run_within(&kr.program, Duration::from_millis(300), BOUND),
        Trial::Failed
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the create was ended at its bound: {:?}",
        started.elapsed()
    );
    assert_eq!(kr.calls(), vec!["new --invisible --json"], "no close");
}
