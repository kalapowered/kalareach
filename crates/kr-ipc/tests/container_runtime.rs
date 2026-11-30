//! What a container runtime's namespace step shows, and what a case does about it.
//!
//! The decision is a function of the map of the user namespace this process is in and of what the
//! step did, so these cases show it without a host whose sandbox refuses a runtime. The step itself
//! is run against stand-in programs.
#![cfg(unix)]

use std::ffi::OsStr;
use std::time::Duration;

use kr_ipc::testing::container_runtime::{
    NAMESPACE_REFUSAL, REQUIRE_VARIABLE, Ran, Standing, Verdict, judge, map_is_identity,
    run_unshare, standing_given,
};

/// The map of the initial user namespace, and of a sandbox that maps the account's own id alone.
const INITIAL: &str = "         0          0 4294967295\n";
const SANDBOX: &str = "      1000          0          1\n";

/// What a rootless runtime prints where its sandbox does not let it make a user namespace.
fn refusal() -> Ran {
    Ran::Failed(format!(
        "exit status: 1: time=\"now\" level=warning msg=\"not a shared mount\"\n{NAMESPACE_REFUSAL}\n"
    ))
}

/// The refusal stands a case down inside another user namespace and nowhere else: in the initial
/// one, or where there is no map to read, the same words are a broken install.
#[test]
fn the_refusal_of_a_namespace_stands_a_case_down_only_inside_another_user_namespace() {
    assert_eq!(judge(Some(INITIAL), &Ran::Worked), Verdict::Usable);
    assert_eq!(judge(Some(SANDBOX), &Ran::Worked), Verdict::Usable);

    match judge(Some(SANDBOX), &refusal()) {
        Verdict::StandDown(why) => assert!(why.contains(NAMESPACE_REFUSAL), "{why}"),
        other => panic!("the refusal inside a sandbox read {other:?}"),
    }
    for map in [Some(INITIAL), None] {
        assert!(
            matches!(judge(map, &refusal()), Verdict::Broken(_)),
            "{map:?}"
        );
    }
}

/// Any other end of the step fails the case: a failure that is not the refusal, a step that does not
/// end, and one that cannot be started are not a reason to stand down, in a sandbox or out of one.
#[test]
fn a_step_that_fails_in_any_other_way_fails_the_case() {
    let others = [
        Ran::Failed("exit status: 125: Error: no space left on device".to_owned()),
        Ran::NotEnded,
        Ran::NotStarted("permission denied".to_owned()),
    ];
    for map in [Some(INITIAL), Some(SANDBOX), None] {
        for ran in &others {
            assert!(
                matches!(judge(map, ran), Verdict::Broken(_)),
                "{map:?}: {ran:?}"
            );
        }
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

/// The step is run as `<runtime> unshare true`, and what it came to is read from the program's end.
#[test]
fn the_step_reads_what_the_runtime_did() {
    let directory = kr_ipc::testing::PrivateTempDir::create();
    let program = |name: &str, body: &str| {
        let text = directory.path().join(format!("{name}.text"));
        std::fs::write(&text, format!("#!/bin/sh\n{body}\n")).expect("the stand-in runtime");
        let program = directory.path().join(name);
        kr_ipc::testing::place_program(&text, &program);
        program
    };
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
        Ran::Failed(said) => assert!(said.contains(NAMESPACE_REFUSAL), "{said}"),
        other => panic!("a program that refuses read {other:?}"),
    }

    let stalled = program("stalled", "exec sleep 120");
    assert!(matches!(
        run_unshare(stalled.as_os_str(), Duration::from_secs(1)),
        Ran::NotEnded
    ));

    let missing = directory.path().join("missing");
    assert!(matches!(
        run_unshare(missing.as_os_str(), bound),
        Ran::NotStarted(_)
    ));
}
