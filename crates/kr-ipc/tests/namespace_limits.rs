//! The users a list needs mapped and the process namespace a reader of the machine needs, and what
//! a case does where the host leaves them out.
//!
//! The decision is a function of the host's answer, the user map and the run's environment, so
//! these cases show it on a host that maps every user and runs in the machine's own process
//! namespace. A case that needs the run's environment to differ puts its assertions in a fixture
//! that a child of the case runs, because a test program cannot change its own environment.
#![cfg(target_os = "linux")]

use std::ffi::OsStr;
use std::io;

use kr_ipc::testing::account_launchd::run_fixture_as;
use kr_ipc::testing::namespace_limits::{
    INITIAL_PID_NAMESPACE_VARIABLE, MAPPED_USERS_VARIABLE, Settled, Tried, settle_list,
    settle_list_given, settle_namespace, settle_namespace_given, try_list, user_is_left_out,
};

/// A host that maps every user, and one that maps its own user alone.
const MAPS_ALL: &str = "         0          0 4294967295\n";
const MAPS_ONE: &str = "      1000          0          1\n";

/// The forty users a long list names, each above the file's owner, which is user 1000.
fn named() -> Vec<u32> {
    (1001..=1040).collect()
}

/// What a host says to a list that names a user its namespace leaves out.
fn invalid() -> io::Error {
    io::Error::from_raw_os_error(22)
}

/// A user map to read an answer against, where there is one, and the answer a host gave.
type Answer = (Option<&'static str>, fn() -> io::Error);

/// A user map names a user when one of its lines does, and no other.
#[test]
fn a_user_map_names_the_users_its_lines_cover() {
    assert!(!user_is_left_out(MAPS_ALL, 1001));
    assert!(!user_is_left_out(MAPS_ONE, 1000));
    assert!(user_is_left_out(MAPS_ONE, 1001));
    assert!(user_is_left_out(MAPS_ONE, 999));
    assert!(user_is_left_out("1000 0\nnot numbers here\n", 1000));
}

/// A list the host takes is run on, whether or not the run requires mapped users.
#[test]
fn a_list_the_host_takes_is_run_on_and_does_not_stand_the_case_down() {
    let taken = || try_list(&named(), Some(MAPS_ALL), Ok(()));
    let tried = taken();
    assert!(matches!(tried, Tried::Taken), "{tried:?}");
    assert_eq!(settle_list_given(taken(), None), Settled::Run);
    assert_eq!(
        settle_list_given(taken(), Some(OsStr::new("1"))),
        Settled::Run
    );
}

/// A refusal is the namespace's when the map leaves out a user the list names, and the users it
/// leaves out are the ones named.
#[test]
fn a_refusal_for_users_the_map_leaves_out_is_the_namespaces() {
    let one_user = try_list(&named(), Some(MAPS_ONE), Err(invalid()));
    assert!(
        matches!(&one_user, Tried::Unmapped(users) if *users == named()),
        "{one_user:?}"
    );

    // One of the forty is mapped: the namespace still leaves out the other thirty-nine.
    let mixed = try_list(&named(), Some("1000 0 1\n1005 5 1\n"), Err(invalid()));
    let expected: Vec<u32> = named().into_iter().filter(|user| *user != 1005).collect();
    assert!(
        matches!(&mixed, Tried::Unmapped(users) if *users == expected),
        "{mixed:?}"
    );
}

/// An answer that is no refusal of an unmapped user fails the case, and does not become a
/// stand-down.
#[test]
fn an_answer_that_is_no_refusal_of_an_unmapped_user_fails_the_case_and_is_not_a_stand_down() {
    // The same refusal where the map names every user, or where there is no map to read; a volume
    // that takes no list (`EOPNOTSUPP`) or a shorter one (`EFBIG`, `ENOSPC`); a path that cannot be
    // reached (`EACCES`); and an error that carries no error number.
    let answers: [Answer; 7] = [
        (Some(MAPS_ALL), invalid),
        (None, invalid),
        (Some(MAPS_ONE), || io::Error::from_raw_os_error(95)),
        (Some(MAPS_ONE), || io::Error::from_raw_os_error(27)),
        (Some(MAPS_ONE), || io::Error::from_raw_os_error(28)),
        (Some(MAPS_ONE), || io::Error::from_raw_os_error(13)),
        (Some(MAPS_ONE), || {
            io::Error::new(io::ErrorKind::PermissionDenied, "no number")
        }),
    ];
    for (map, answer) in answers {
        let said = answer().to_string();
        let tried = try_list(&named(), map, Err(answer()));
        assert!(matches!(tried, Tried::Failed(_)), "{said}: {tried:?}");
        match settle_list_given(tried, None) {
            Settled::Fail(message) => assert!(message.contains(&said), "{said}: {message}"),
            other => panic!("{said} read as {other:?}"),
        }
    }
}

/// A run that requires mapped users fails where a case would stand down, and says which variable and
/// why; any other run stands down for the reason.
#[test]
fn a_run_that_requires_mapped_users_fails_where_the_case_would_stand_down() {
    let unmapped = || try_list(&named(), Some(MAPS_ONE), Err(invalid()));
    let Settled::StandDown(reason) = settle_list_given(unmapped(), None) else {
        panic!("a run that does not require mapped users did not stand the case down");
    };
    assert!(reason.contains("1001"), "{reason}");
    match settle_list_given(unmapped(), Some(OsStr::new("1"))) {
        Settled::Fail(message) => {
            assert!(message.contains(MAPPED_USERS_VARIABLE), "{message}");
            assert!(message.contains(&reason), "{message}");
        }
        other => panic!("a run that requires mapped users read {other:?}"),
    }
}

/// What a child of the case below runs: a case on a host that leaves the users out, which stands
/// down where the run does not require them mapped and fails where it does.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_host_that_maps_one_user() {
    assert!(!settle_list(try_list(
        &named(),
        Some(MAPS_ONE),
        Err(invalid())
    )));
}

/// A case that stands down writes one line with its whole name and the reason, which a plain run
/// shows, and a run that requires mapped users fails the case instead.
#[test]
fn a_case_whose_host_leaves_users_out_says_why_in_one_line_and_a_required_one_fails() {
    let program = std::env::current_exe().expect("this test program's path");
    let fixture = concat!(module_path!(), "::the_fixture_of_a_host_that_maps_one_user");
    let Settled::StandDown(reason) =
        settle_list_given(try_list(&named(), Some(MAPS_ONE), Err(invalid())), None)
    else {
        panic!("the host that maps one user does not stand the case down");
    };

    let optional = run_fixture_as(&program, fixture, &[(MAPPED_USERS_VARIABLE, None)]);
    assert!(optional.passed, "{}", optional.log);
    let line = format!("stood down the_fixture_of_a_host_that_maps_one_user: {reason}\n");
    assert_eq!(optional.log.matches(&line).count(), 1, "{}", optional.log);
    assert_eq!(
        optional.log.matches("stood down ").count(),
        1,
        "{}",
        optional.log
    );

    let required = run_fixture_as(
        &program,
        fixture,
        &[(MAPPED_USERS_VARIABLE, Some(OsStr::new("1")))],
    );
    assert!(!required.passed, "{}", required.log);
    assert!(
        required.log.contains(MAPPED_USERS_VARIABLE),
        "{}",
        required.log
    );
    assert!(!required.log.contains("stood down "), "{}", required.log);
}

/// A process in the machine's own process namespace runs the case, whether or not the run requires
/// it.
#[test]
fn a_process_in_the_machines_own_namespace_runs_the_case_and_is_not_stood_down() {
    assert_eq!(settle_namespace_given(Ok(true), None), Settled::Run);
    assert_eq!(
        settle_namespace_given(Ok(true), Some(OsStr::new("1"))),
        Settled::Run
    );
}

/// A process in a namespace of its own stands the case down, with the reason, where the run does
/// not require the machine's; a run that requires it fails the case, and says which variable and
/// why.
#[test]
fn a_run_that_requires_the_machines_namespace_fails_where_the_case_would_stand_down() {
    let Settled::StandDown(reason) = settle_namespace_given(Ok(false), None) else {
        panic!("a process in a namespace of its own did not stand the case down");
    };
    assert!(reason.contains("process table"), "{reason}");
    match settle_namespace_given(Ok(false), Some(OsStr::new("1"))) {
        Settled::Fail(message) => {
            assert!(
                message.contains(INITIAL_PID_NAMESPACE_VARIABLE),
                "{message}"
            );
            assert!(message.contains(&reason), "{message}");
        }
        other => panic!("a run that requires the machine's namespace read {other:?}"),
    }
}

/// A namespace that could not be read fails the case, whether or not the run requires the
/// machine's, and does not become a stand-down.
#[test]
fn a_namespace_that_cannot_be_read_fails_the_case_and_is_not_a_stand_down() {
    for required in [None, Some(OsStr::new("1"))] {
        match settle_namespace_given(Err("no link to read".to_owned()), required) {
            Settled::Fail(message) => assert!(message.contains("no link to read"), "{message}"),
            other => {
                panic!("a namespace that could not be read, with {required:?}, read {other:?}")
            }
        }
    }
}

/// What a child of the case below runs: a case in a namespace of its own, which stands down where
/// the run does not require the machine's and fails where it does.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_process_in_a_namespace_of_its_own() {
    assert!(!settle_namespace(Ok(false)));
}

/// A case that stands down writes one line with its whole name and the reason, which a plain run
/// shows, and a run that requires the machine's process namespace fails the case instead.
#[test]
fn a_case_in_a_namespace_of_its_own_says_why_in_one_line_and_a_required_one_fails() {
    let program = std::env::current_exe().expect("this test program's path");
    let fixture = concat!(
        module_path!(),
        "::the_fixture_of_a_process_in_a_namespace_of_its_own"
    );
    let Settled::StandDown(reason) = settle_namespace_given(Ok(false), None) else {
        panic!("a process in a namespace of its own does not stand the case down");
    };

    let optional = run_fixture_as(&program, fixture, &[(INITIAL_PID_NAMESPACE_VARIABLE, None)]);
    assert!(optional.passed, "{}", optional.log);
    let line = format!("stood down the_fixture_of_a_process_in_a_namespace_of_its_own: {reason}\n");
    assert_eq!(optional.log.matches(&line).count(), 1, "{}", optional.log);
    assert_eq!(
        optional.log.matches("stood down ").count(),
        1,
        "{}",
        optional.log
    );

    let required = run_fixture_as(
        &program,
        fixture,
        &[(INITIAL_PID_NAMESPACE_VARIABLE, Some(OsStr::new("1")))],
    );
    assert!(!required.passed, "{}", required.log);
    assert!(
        required.log.contains(INITIAL_PID_NAMESPACE_VARIABLE),
        "{}",
        required.log
    );
    assert!(!required.log.contains("stood down "), "{}", required.log);
}
