//! What a container runtime's namespace step shows, and what a case does about it.
//!
//! The decision is a function of the map of the user namespace this process is in and of what the
//! step did, so these cases show it without a host whose sandbox refuses a runtime. The step itself
//! is run against stand-in programs.
#![cfg(unix)]

use std::ffi::OsStr;
use std::time::{Duration, Instant};

use kr_ipc::testing::container_runtime::{
    NAMESPACE_REFUSAL, OUTPUT_LIMIT, REQUIRE_VARIABLE, Ran, Said, Standing, Verdict, judge,
    map_is_identity, namespace_refusal_in, run_unshare, standing_given, step_applies,
};

/// What `run_unshare` documents as its least allowance for the output of a call that has ended.
const OUTPUT_GRACE: Duration = Duration::from_secs(2);

/// What a busy host may add to a call's documented time before a case calls it late.
const SLACK: Duration = Duration::from_secs(5);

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
/// not stand a case down. The probe itself says the output is too long: a probe that went on past
/// the limit would drop the end of the stream and still find no refusal, so the verdict alone would
/// not tell.
#[test]
fn output_past_the_limit_fails_the_case_even_when_it_ends_in_the_refusal() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    for (name, stream) in [("wordy-out", 1), ("wordy-err", 2)] {
        let program = stand_in(
            directory.path(),
            name,
            &format!(
                "head -c 3000000 /dev/zero | tr '\\0' x >&{stream}; echo >&{stream}; \
                 echo '{NAMESPACE_REFUSAL}' >&{stream}; exit 1"
            ),
        );
        let ran = run_unshare(program.as_os_str(), Duration::from_secs(30));
        assert!(matches!(ran, Ran::OutputTooLong), "{name}: {ran:?}");
        let verdict = judge(&ran);
        assert!(matches!(verdict, Verdict::Broken(_)), "{name}: {verdict:?}");
    }
}

/// What the file `told` holds once a whole line is in it, read every twentieth of a second until
/// `within` has passed; `None` where it has not come by then. A file never blocks the reader, so
/// the wait ends at its deadline on every path.
fn line_in(told: &std::path::Path, within: Duration) -> Option<String> {
    let by = Instant::now() + within;
    loop {
        if let Ok(text) = std::fs::read_to_string(told)
            && text.ends_with('\n')
        {
            return Some(text);
        }
        if Instant::now() >= by {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The probe stops reading at its deadline: what a descendant prints after the probe has returned
/// finds the pipe closed. The descendant writes a few bytes every tenth of a second, tells a file
/// what its write came to, and ends by itself after a minute at the latest. The probe returns within
/// its documented time, and the file is read under a deadline: where the descendant says nothing
/// by then, the case fails.
#[test]
fn what_a_descendant_prints_after_the_probe_has_returned_is_not_read() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let told = directory.path().join("told");
    let bound = Duration::from_secs(1);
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
    let begun = Instant::now();
    let ran = run_unshare(program.as_os_str(), bound);
    let elapsed = begun.elapsed();
    // The descendant's first failed write comes within a tenth of a second of the probe's return.
    let word = line_in(&told, Duration::from_secs(10));
    assert!(matches!(ran, Ran::OutputHeld), "{ran:?}");
    assert!(
        elapsed >= bound && elapsed < bound.max(OUTPUT_GRACE) + SLACK,
        "the probe returned after {elapsed:?}, for a bound of {bound:?}"
    );
    assert!(
        word.is_some(),
        "the descendant said nothing within ten seconds of the probe's return"
    );
    let word = word.unwrap_or_default();
    // A shell that failed to write keeps the unwritten byte and puts it in front of the next thing
    // it writes, so the word may follow it.
    assert!(
        word.trim().ends_with("closed"),
        "the probe went on reading after it returned: {word:?}"
    );
}

/// A call that ends with success while a process it started still holds its output has not worked:
/// the probe says the output is held, within its documented time, as it does for a call that fails.
#[test]
fn a_call_that_ends_with_success_while_its_output_is_held_has_not_worked() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let program = stand_in(directory.path(), "holding-success", "sleep 10 &\nexit 0");
    let bound = Duration::from_secs(1);
    let begun = Instant::now();
    let ran = run_unshare(program.as_os_str(), bound);
    let elapsed = begun.elapsed();
    assert!(matches!(ran, Ran::OutputHeld), "{ran:?}");
    assert!(
        elapsed >= bound && elapsed < bound.max(OUTPUT_GRACE) + SLACK,
        "the probe returned after {elapsed:?}, for a bound of {bound:?}"
    );
    assert!(matches!(judge(&ran), Verdict::Broken(_)));
}

/// A call that ends with success has not worked when a process it started goes on to print past the
/// limit: the output is read to its end, or to the limit, before success is accepted. The process
/// prints 300000 bytes ten times, a tenth of a second apart, after the call itself has ended.
#[test]
fn a_call_that_ends_with_success_has_not_worked_when_its_output_passes_the_limit_after_it() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let program = stand_in(
        directory.path(),
        "wordy-after-success",
        "( i=0\n\
         while [ $i -lt 10 ]; do\n\
         head -c 300000 /dev/zero | tr '\\0' x\n\
         i=$((i+1)); sleep 0.1\n\
         done ) &\n\
         exit 0",
    );
    let ran = run_unshare(program.as_os_str(), Duration::from_secs(30));
    assert!(matches!(ran, Ran::OutputTooLong), "{ran:?}");
    assert!(matches!(judge(&ran), Verdict::Broken(_)));
}

/// Output of exactly the limit is read, and one byte more is too much, from a call that ends with
/// success.
#[test]
fn output_of_exactly_the_limit_works_and_one_byte_more_does_not() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let bound = Duration::from_secs(30);
    for (name, stream) in [("limit-out", 1), ("limit-err", 2)] {
        let exact = stand_in(
            directory.path(),
            name,
            &format!("head -c {OUTPUT_LIMIT} /dev/zero | tr '\\0' x >&{stream}\nexit 0"),
        );
        let ran = run_unshare(exact.as_os_str(), bound);
        assert!(matches!(ran, Ran::Worked), "{name}: {ran:?}");

        let one_more = stand_in(
            directory.path(),
            &format!("{name}-and-one"),
            &format!(
                "head -c {} /dev/zero | tr '\\0' x >&{stream}\nexit 0",
                OUTPUT_LIMIT + 1
            ),
        );
        let ran = run_unshare(one_more.as_os_str(), bound);
        assert!(matches!(ran, Ran::OutputTooLong), "{name}: {ran:?}");
    }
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
