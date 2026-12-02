//! The whole machine's process table, and what a case does where this process does not see it.
//!
//! Whether the table is the machine's is a function of the process namespace this process is in, so
//! these cases show it without a host that lacks the whole table. A case that needs the run's
//! environment to differ puts its assertions in a fixture that a child of the case runs, because a
//! test program cannot change its own environment.

use std::ffi::OsStr;
use std::path::Path;

use kr_ipc::testing::account_launchd::run_fixture_as;
use kr_ipc::testing::whole_process_view::{
    INITIAL_PID_NAMESPACE, REQUIRE_VARIABLE, Read, Settled, settle, settle_given,
    whole_process_view_where_possible_at,
};

/// The name of a process namespace that is not the initial one, and one that is the initial one's
/// neighbour.
const ANOTHER_NAMESPACE: &str = "pid:[4026532456]";
const NEAR_MISS: &str = "pid:[4026531837]";

/// The initial process namespace is the one the kernel names `pid:[4026531836]`.
#[test]
fn the_initial_process_namespace_is_the_one_the_kernel_names() {
    assert_eq!(INITIAL_PID_NAMESPACE, "pid:[4026531836]");
}

/// A process in the initial namespace goes on, whether or not the run requires the whole table.
#[test]
fn a_process_in_the_initial_namespace_goes_on_whether_or_not_the_run_requires_the_table() {
    for required in [None, Some(OsStr::new("1"))] {
        assert_eq!(
            settle_given(Read::Name(INITIAL_PID_NAMESPACE), required),
            Settled::Go
        );
    }
}

/// A process in another namespace stands the case down for a reason that names the namespace, and a
/// run that requires the whole table, whatever value the variable holds, even an empty one, fails
/// the case with that reason and the variable. A name that only resembles the initial one is
/// another namespace.
#[test]
fn a_run_that_requires_the_table_fails_where_the_case_would_stand_down() {
    for name in [ANOTHER_NAMESPACE, NEAR_MISS, "", "pid:[4026531836] "] {
        let reason = match settle_given(Read::Name(name), None) {
            Settled::StandDown(reason) => reason,
            other => panic!("the namespace {name:?} read {other:?}"),
        };
        assert!(reason.contains(name), "{reason}");
        for required in [OsStr::new("1"), OsStr::new("")] {
            match settle_given(Read::Name(name), Some(required)) {
                Settled::Fail(message) => {
                    assert!(message.contains(REQUIRE_VARIABLE), "{message}");
                    assert!(message.contains(&reason), "{message}");
                }
                other => panic!("a run that requires the table read {other:?} for {name:?}"),
            }
        }
    }
}

/// A link that cannot be read is neither the initial namespace nor another one: the case fails
/// whether or not the run requires the whole table, and never stands down.
#[test]
fn a_link_that_cannot_be_read_fails_the_case_whether_or_not_the_run_requires_the_table() {
    for required in [None, Some(OsStr::new("1"))] {
        let read = Read::Unreadable("the link is gone".to_owned());
        match settle_given(read, required) {
            Settled::Fail(message) => assert!(message.contains("the link is gone"), "{message}"),
            other => panic!("an unreadable link read {other:?}"),
        }
    }
}

/// A target that is not Linux has no process namespaces, so its table is taken as whole, whether or
/// not the run requires it.
#[test]
fn a_target_that_is_not_linux_goes_on_whether_or_not_the_run_requires_the_table() {
    for required in [None, Some(OsStr::new("1"))] {
        assert_eq!(settle_given(Read::NotLinux, required), Settled::Go);
    }
}

/// On a target that is not Linux the function the cases call reads no namespace and goes on.
#[cfg(not(target_os = "linux"))]
#[test]
fn on_a_target_that_is_not_linux_the_cases_go_on() {
    assert!(kr_ipc::testing::whole_process_view::whole_process_view_where_possible());
}

/// What a child of the cases below runs: a case in the initial namespace, which goes on.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_process_in_the_initial_namespace() {
    assert!(
        settle(Read::Name(INITIAL_PID_NAMESPACE)),
        "the case does not go on in the initial namespace"
    );
}

/// What a child runs: a case in another namespace, which stands down where the run does not require
/// the whole table and fails where it does.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_process_in_another_namespace() {
    if !settle(Read::Name(ANOTHER_NAMESPACE)) {
        return;
    }
    panic!("the case's assertions were reached in another process namespace");
}

/// What a child runs: a case whose namespace link cannot be read, which fails.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_process_whose_namespace_cannot_be_read() {
    if !settle(Read::Unreadable("the link is gone".to_owned())) {
        return;
    }
    panic!("the case's assertions were reached where the namespace link cannot be read");
}

/// What a child runs: a case that reads its namespace from a link that is not there, which fails.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_namespace_link_that_is_not_there() {
    if !whole_process_view_where_possible_at(Path::new("/no/such/ns/pid")) {
        return;
    }
    panic!("the case's assertions were reached where the namespace link is not there");
}

/// What a child runs: a case that reads its namespace from a private link that names the initial
/// namespace, which goes on.
#[cfg(unix)]
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_namespace_link_that_names_the_initial_namespace() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let link = folder.path().join("pid");
    std::os::unix::fs::symlink(INITIAL_PID_NAMESPACE, &link)
        .expect("the link is made in the private folder");
    assert!(
        whole_process_view_where_possible_at(&link),
        "the case does not go on where the link names the initial namespace"
    );
}

/// The name of a fixture of this program, whole.
macro_rules! fixture {
    ($name:literal) => {
        concat!(module_path!(), "::", $name)
    };
}

/// A case in the initial namespace reaches its assertions, with the variable set and unset, and
/// writes no line that says it stood down.
#[test]
fn a_case_in_the_initial_namespace_reaches_its_assertions() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_process_in_the_initial_namespace"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(run.passed, "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case in another namespace, with the variable unset, writes one line with its whole name and the
/// reason, and passes.
#[test]
fn a_case_in_another_namespace_says_why_in_one_line_and_passes() {
    let program = std::env::current_exe().expect("this test program's path");
    let Settled::StandDown(reason) = settle_given(Read::Name(ANOTHER_NAMESPACE), None) else {
        panic!("another namespace does not stand the case down");
    };

    let run = run_fixture_as(
        &program,
        fixture!("the_fixture_of_a_process_in_another_namespace"),
        &[(REQUIRE_VARIABLE, None)],
    );
    assert!(run.passed, "{}", run.log);
    let line = format!("stood down the_fixture_of_a_process_in_another_namespace: {reason}\n");
    assert_eq!(run.log.matches(&line).count(), 1, "{}", run.log);
    assert_eq!(run.log.matches("stood down ").count(), 1, "{}", run.log);
}

/// A case in another namespace, with the variable set to any value, even an empty one, fails, and
/// says which variable and why, with no line that says it stood down.
#[test]
fn a_case_in_another_namespace_fails_where_the_run_requires_the_table() {
    let program = std::env::current_exe().expect("this test program's path");
    let Settled::StandDown(reason) = settle_given(Read::Name(ANOTHER_NAMESPACE), None) else {
        panic!("another namespace does not stand the case down");
    };

    for required in [OsStr::new("1"), OsStr::new("")] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_process_in_another_namespace"),
            &[(REQUIRE_VARIABLE, Some(required))],
        );
        assert!(!run.passed, "{}", run.log);
        assert!(run.log.contains(REQUIRE_VARIABLE), "{}", run.log);
        assert!(run.log.contains(&reason), "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case whose namespace link cannot be read fails with the variable set and unset, and never
/// writes a line that says it stood down.
#[test]
fn a_case_whose_namespace_link_cannot_be_read_fails_and_does_not_stand_down() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_process_whose_namespace_cannot_be_read"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(!run.passed, "{}", run.log);
        assert!(run.log.contains("the link is gone"), "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case that reads its namespace from a link that names the initial namespace goes on, with the
/// variable set and unset, and writes no line that says it stood down.
#[cfg(unix)]
#[test]
fn a_case_that_reads_a_link_that_names_the_initial_namespace_reaches_its_assertions() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_namespace_link_that_names_the_initial_namespace"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(run.passed, "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case that reads its namespace from a link that is not there fails with the variable set and
/// unset, says that the namespace cannot be read and which link it is, and never writes a line that
/// says it stood down.
#[test]
fn a_case_whose_namespace_link_is_not_there_fails_and_does_not_stand_down() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_namespace_link_that_is_not_there"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(!run.passed, "{}", run.log);
        assert!(
            run.log.contains(
                "the process namespace of this process cannot be read: /no/such/ns/pid: "
            ),
            "{}",
            run.log
        );
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}
