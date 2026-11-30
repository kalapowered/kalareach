//! What a container runtime's namespace step shows, and what a case does about it.
//!
//! The decision is a function of the map of the user namespace this process is in and of what the
//! step did, so these cases show it without a host whose sandbox refuses a runtime. The step itself
//! is run against stand-in programs.
#![cfg(unix)]

use std::ffi::OsStr;
use std::time::Duration;

use kr_ipc::testing::container_runtime::{
    NAMESPACE_REFUSAL, REQUIRE_VARIABLE, Ran, Said, Standing, Verdict, judge, map_is_identity,
    namespace_refusal_in, run_unshare, standing_given, step_applies,
};

/// The map of the initial user namespace, and of a sandbox that maps the account's own id alone.
const INITIAL: &str = "         0          0 4294967295\n";
const SANDBOX: &str = "      1000          0          1\n";

/// What a call that failed printed on its standard error alone.
fn on_stderr(text: String) -> Said {
    Said {
        stdout: String::new(),
        stderr: text,
    }
}

/// What a rootless runtime prints where its sandbox does not let it make a user namespace, and the
/// code it ends with.
fn refusal() -> Ran {
    Ran::Failed {
        code: Some(1),
        said: on_stderr(format!(
            "time=\"now\" level=warning msg=\"not a shared mount\"\n{NAMESPACE_REFUSAL}\n"
        )),
    }
}

/// A stand-in runtime named `name` in `directory`, a shell program with the text `body`.
fn stand_in(directory: &std::path::Path, name: &str, body: &str) -> std::path::PathBuf {
    let text = directory.join(format!("{name}.text"));
    std::fs::write(&text, format!("#!/bin/sh\n{body}\n")).expect("the stand-in runtime");
    let program = directory.join(name);
    kr_ipc::testing::place_program(&text, &program);
    program
}

/// The namespace step is made inside another user namespace and nowhere else: in the initial one, or
/// where there is no map to read, a case runs and fails for itself if the runtime cannot work.
#[test]
fn the_namespace_step_is_made_only_inside_another_user_namespace() {
    assert!(step_applies(Some(SANDBOX)));
    assert!(!step_applies(Some(INITIAL)));
    assert!(!step_applies(None));
}

/// The refusal of a namespace stands a case down, from either stream, and a step that worked does
/// not.
#[test]
fn the_refusal_of_a_namespace_stands_a_case_down() {
    assert_eq!(judge(&Ran::Worked), Verdict::Usable);
    let on_stdout = Ran::Failed {
        code: Some(1),
        said: Said {
            stdout: NAMESPACE_REFUSAL.to_owned(),
            stderr: String::new(),
        },
    };
    for ran in [refusal(), on_stdout] {
        match judge(&ran) {
            Verdict::StandDown(why) => assert!(why.contains(NAMESPACE_REFUSAL), "{why}"),
            other => panic!("the refusal read {other:?}"),
        }
    }
}

/// Any other end of the step fails the case: a failure that is not the refusal, the refusal's words
/// inside other words or split across the two streams, the refusal from a call that a signal ended,
/// a step that does not end, one whose output a descendant holds, one that printed more than the
/// limit, one whose output could not be read, and one that cannot be started are not a reason to
/// stand down.
#[test]
fn a_step_that_fails_in_any_other_way_fails_the_case() {
    let failed = |code, said: String| Ran::Failed {
        code,
        said: on_stderr(said),
    };
    let split = Ran::Failed {
        code: Some(1),
        said: Said {
            stdout: "cannot clone: ".to_owned(),
            stderr: "Operation not permitted".to_owned(),
        },
    };
    let others = [
        failed(Some(125), "Error: no space left on device".to_owned()),
        failed(Some(1), format!("Error: {NAMESPACE_REFUSAL}")),
        failed(Some(1), format!("{NAMESPACE_REFUSAL}: and more words")),
        failed(Some(1), format!("not {NAMESPACE_REFUSAL}")),
        failed(None, format!("{NAMESPACE_REFUSAL}\n")),
        split,
        Ran::NotEnded,
        Ran::OutputHeld,
        Ran::OutputTooLong,
        Ran::OutputUnreadable("input/output error".to_owned()),
        Ran::NotStarted("permission denied".to_owned()),
    ];
    for ran in &others {
        assert!(matches!(judge(ran), Verdict::Broken(_)), "{ran:?}");
    }
}

/// The initial user namespace's map is the identity whatever the padding of its fields, and no
/// other map is.
#[test]
fn only_the_initial_user_namespaces_map_is_the_identity() {
    assert!(map_is_identity(INITIAL));
    assert!(map_is_identity("0 0 4294967295"));
    assert!(!map_is_identity(SANDBOX));
    assert!(!map_is_identity("0 1000 1\n"));
    assert!(!map_is_identity(""));
}

/// A run that requires a container runtime fails where a case would stand down, naming the variable
/// and the reason, and any other run stands down for the reason.
#[test]
fn a_run_that_requires_a_runtime_fails_where_a_case_would_stand_down() {
    let why = "podman is not installed on this machine";
    assert_eq!(
        standing_given(why, None),
        Standing::StandDown(why.to_owned())
    );
    match standing_given(why, Some(OsStr::new("1"))) {
        Standing::Fail(message) => {
            assert!(message.contains(REQUIRE_VARIABLE), "{message}");
            assert!(message.contains(why), "{message}");
        }
        other => panic!("a run that requires a runtime read {other:?}"),
    }
}

/// The step is run as `<runtime> unshare true`, and what it came to is read from the program's end:
/// its exit code or the signal that ended it, what it printed however much that is, and a call that
/// does not end, or whose output is held, returns.
#[test]
fn the_step_reads_what_the_runtime_did() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let program = |name: &str, body: &str| stand_in(directory.path(), name, body);
    let bound = Duration::from_secs(30);

    let working = program("working", r#"[ "$1 $2" = "unshare true" ] || exit 9"#);
    assert!(matches!(
        run_unshare(working.as_os_str(), bound),
        Ran::Worked
    ));

    let refusing = program(
        "refusing",
        &format!("echo '{NAMESPACE_REFUSAL}' >&2; exit 1"),
    );
    match run_unshare(refusing.as_os_str(), bound) {
        Ran::Failed {
            code: Some(1),
            said,
        } => assert_eq!(said, on_stderr(NAMESPACE_REFUSAL.to_owned())),
        other => panic!("a program that refuses read {other:?}"),
    }

    // The refusal's words from a call that a signal ended carry no exit code.
    let killed = program(
        "killed",
        &format!("echo '{NAMESPACE_REFUSAL}' >&2; kill -KILL $$"),
    );
    match run_unshare(killed.as_os_str(), bound) {
        Ran::Failed { code: None, said } => {
            assert_eq!(said, on_stderr(NAMESPACE_REFUSAL.to_owned()));
        }
        other => panic!("a program that a signal ended read {other:?}"),
    }

    // More output than a pipe holds is read while the call runs, and its last line is kept.
    let wordy = program(
        "wordy",
        &format!(
            "head -c 200000 /dev/zero | tr '\\0' x >&2; echo >&2; echo '{NAMESPACE_REFUSAL}' >&2; exit 1"
        ),
    );
    match run_unshare(wordy.as_os_str(), bound) {
        Ran::Failed {
            code: Some(1),
            said,
        } => {
            assert!(said.stderr.len() > 200_000, "{} bytes", said.stderr.len());
            assert!(
                said.stderr.ends_with(NAMESPACE_REFUSAL),
                "the end of what it said"
            );
            assert_eq!(said.stdout, "", "nothing was printed on the other stream");
        }
        other => panic!("a program that prints much read {other:?}"),
    }

    let stalled = program("stalled", "exec sleep 120");
    assert!(matches!(
        run_unshare(stalled.as_os_str(), Duration::from_secs(1)),
        Ran::NotEnded
    ));

    // A process that the call started holds its output after the call has ended; the process ends
    // by itself, later.
    let holding = program("holding", "sleep 10 &\nexit 1");
    assert!(matches!(
        run_unshare(holding.as_os_str(), Duration::from_secs(1)),
        Ran::OutputHeld
    ));

    let missing = directory.path().join("missing");
    assert!(matches!(
        run_unshare(missing.as_os_str(), bound),
        Ran::NotStarted(_)
    ));
}

/// What the namespace step of a stand-in runtime whose program is `body` comes to, as the probe
/// judges it.
fn verdict_of(directory: &std::path::Path, name: &str, body: &str) -> Verdict {
    let program = stand_in(directory, name, body);
    judge(&run_unshare(program.as_os_str(), Duration::from_secs(30)))
}

/// The refusal is a whole line of one stream: the two streams are never read as one text, so words
/// that begin on one stream and end on the other are not the refusal.
#[test]
fn a_refusal_split_across_the_two_streams_is_not_a_refusal() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let (first, rest) = NAMESPACE_REFUSAL.split_at("cannot clone: ".len());

    let on_stderr_after = verdict_of(
        directory.path(),
        "split-out-then-err",
        &format!("printf '{first}'; echo '{rest}' >&2; exit 1"),
    );
    assert!(
        matches!(on_stderr_after, Verdict::Broken(_)),
        "{on_stderr_after:?}"
    );

    let on_stdout_after = verdict_of(
        directory.path(),
        "split-err-then-out",
        &format!("printf '{first}' >&2; echo '{rest}'; exit 1"),
    );
    assert!(
        matches!(on_stdout_after, Verdict::Broken(_)),
        "{on_stdout_after:?}"
    );

    // A split inside a word, which no whitespace at the join could set apart.
    let (inside, tail) = NAMESPACE_REFUSAL.split_at(NAMESPACE_REFUSAL.len() - "mitted".len());
    let inside_a_word = verdict_of(
        directory.path(),
        "split-inside-a-word",
        &format!("printf '{inside}'; echo '{tail}' >&2; exit 1"),
    );
    assert!(
        matches!(inside_a_word, Verdict::Broken(_)),
        "{inside_a_word:?}"
    );
}

/// A last line with no newline on one stream does not join the first line of the other: a refusal
/// on either stream still stands a case down.
#[test]
fn a_last_line_without_a_newline_on_one_stream_does_not_hide_a_refusal_on_the_other() {
    let directory = kr_ipc::testing::PrivateTempDir::create();

    let refusal_on_stderr = verdict_of(
        directory.path(),
        "refusal-err",
        &format!("printf warning; echo '{NAMESPACE_REFUSAL}' >&2; exit 1"),
    );
    assert!(
        matches!(refusal_on_stderr, Verdict::StandDown(_)),
        "{refusal_on_stderr:?}"
    );

    let refusal_on_stdout = verdict_of(
        directory.path(),
        "refusal-out",
        &format!("printf warning >&2; echo '{NAMESPACE_REFUSAL}'; exit 1"),
    );
    assert!(
        matches!(refusal_on_stdout, Verdict::StandDown(_)),
        "{refusal_on_stdout:?}"
    );
}

/// A runtime that prints more than any refusal takes is a failure of the probe, whichever stream it
/// prints on and whatever it ends with: the refusal's line at the end of three million bytes does
/// not stand a case down.
#[test]
fn output_past_the_limit_fails_the_case_even_when_it_ends_in_the_refusal() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    for (name, stream) in [("wordy-out", 1), ("wordy-err", 2)] {
        let verdict = verdict_of(
            directory.path(),
            name,
            &format!(
                "head -c 3000000 /dev/zero | tr '\\0' x >&{stream}; echo >&{stream}; \
                 echo '{NAMESPACE_REFUSAL}' >&{stream}; exit 1"
            ),
        );
        assert!(matches!(verdict, Verdict::Broken(_)), "{name}: {verdict:?}");
    }
}

/// The probe stops reading at its deadline: what a descendant prints after the probe has returned
/// finds the pipe closed. The descendant writes a few bytes every tenth of a second, tells a named
/// pipe what its write came to, and ends by itself after a minute at the latest.
#[test]
fn what_a_descendant_prints_after_the_probe_has_returned_is_not_read() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let told = directory.path().join("told");
    let made = std::process::Command::new("mkfifo")
        .arg(&told)
        .status()
        .expect("mkfifo starts");
    assert!(made.success(), "mkfifo: {made}");
    let program = stand_in(
        directory.path(),
        "printing-descendant",
        &format!(
            "( trap '' PIPE; i=0\n\
             while [ $i -lt 600 ]; do\n\
             printf x || {{ echo closed > '{told}'; exit 0; }}\n\
             i=$((i+1)); sleep 0.1\n\
             done\n\
             echo open > '{told}' ) &\n\
             exit 1",
            told = told.display()
        ),
    );
    // The named pipe is read from before the call starts, so that the descendant's last word never
    // waits for a reader: whatever the probe does, the descendant ends within its minute, and the
    // case ends with it.
    let listener = std::thread::spawn({
        let told = told.clone();
        move || std::fs::read_to_string(told)
    });
    assert!(matches!(
        run_unshare(program.as_os_str(), Duration::from_secs(1)),
        Ran::OutputHeld
    ));
    // A shell that failed to write keeps the unwritten byte and puts it in front of the next thing
    // it writes, so the word may follow it.
    let word = listener
        .join()
        .expect("the listener ends")
        .expect("the descendant's word");
    assert!(
        word.trim().ends_with("closed"),
        "the probe went on reading after it returned: {word:?}"
    );
}

/// The step is asked of a runtime inside another user namespace and not outside one: a runtime that
/// refuses its namespace is a reason to stand down there, one that fails it otherwise fails the
/// case there, and neither is asked in the initial namespace, where the cases run for themselves.
#[test]
fn the_refusal_is_asked_for_only_inside_another_user_namespace() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let refusing = stand_in(
        directory.path(),
        "refusing",
        &format!("echo '{NAMESPACE_REFUSAL}' >&2; exit 1"),
    );
    let unshares_badly = stand_in(
        directory.path(),
        "unshares_badly",
        "echo 'Error: the stand-in cannot' >&2; exit 125",
    );
    let working = stand_in(directory.path(), "working", "exit 0");

    let why = namespace_refusal_in(refusing.as_os_str(), Some(SANDBOX))
        .expect("a refused runtime stands down inside a sandbox");
    assert!(why.contains(NAMESPACE_REFUSAL), "{why}");
    assert_eq!(
        namespace_refusal_in(working.as_os_str(), Some(SANDBOX)),
        None
    );

    let failed = std::panic::catch_unwind(|| {
        namespace_refusal_in(unshares_badly.as_os_str(), Some(SANDBOX))
    });
    let said = failed.expect_err("a step that fails otherwise fails the case");
    let said = said.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(said.contains("the stand-in cannot"), "{said}");

    for map in [Some(INITIAL), None] {
        for program in [&refusing, &unshares_badly, &working] {
            assert_eq!(
                namespace_refusal_in(program.as_os_str(), map),
                None,
                "{map:?}: the step is not made"
            );
        }
    }
}
