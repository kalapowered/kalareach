//! The second group a case needs, and what a case does where the host gives none.
//!
//! The choice of a group is a function of the account's groups, the group a new file is given, the
//! group map and what the host answers to each change, so these cases show it without a host that
//! lacks a group. A case that needs the run's environment to differ puts its assertions in a
//! fixture that a child of the case runs, because a test program cannot change its own environment.
#![cfg(unix)]

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io;

use kr_ipc::testing::account_launchd::run_fixture_as;
use kr_ipc::testing::second_group::{
    Lack, REQUIRE_VARIABLE, Settled, Tried, candidate_groups, group_is_left_out, settle,
    settle_given, try_groups,
};

/// A host that maps the whole range, and one that maps its own group alone.
const MAPS_ALL: &str = "         0          0 4294967295\n";
const MAPS_ONE: &str = "      1000          0          1\n";

/// What a host says to giving a file to a group it will not give it to: `EINVAL` for a group the
/// namespace leaves out, `EPERM` for one the account is not in.
fn invalid() -> io::Error {
    io::Error::from_raw_os_error(22)
}

fn not_permitted() -> io::Error {
    io::Error::from_raw_os_error(1)
}

/// A group that the host refuses is followed by the next one, which it accepts: the first
/// candidate is not taken without the host's answer, and the group a new file is given is not tried.
#[test]
fn a_group_the_host_refuses_is_followed_by_the_next_one_it_accepts() {
    let asked = RefCell::new(Vec::new());
    let tried = try_groups(1000, &[1000, 65534, 100, 7], Some(MAPS_ONE), |group| {
        asked.borrow_mut().push(group);
        if group == 100 { Ok(()) } else { Err(invalid()) }
    });
    assert!(matches!(tried, Tried::Another(100)), "{tried:?}");
    assert_eq!(
        *asked.borrow(),
        [65534, 100],
        "the groups the host was asked, in order"
    );
}

/// A group the host accepts is used, whether or not the run requires a second group.
#[test]
fn a_group_the_host_accepts_is_used_and_does_not_stand_the_case_down() {
    let accepted = || try_groups(1000, &[1000, 100], Some(MAPS_ALL), |_| Ok(()));
    assert_eq!(settle_given(accepted(), None), Settled::Use(100));
    assert_eq!(
        settle_given(accepted(), Some(OsStr::new("1"))),
        Settled::Use(100)
    );
}

/// What the host lacks is told apart: no other group at all, a namespace that leaves the other
/// groups out, and a host that refuses a group the namespace maps.
#[test]
fn what_the_host_lacks_is_told_apart_by_kind() {
    let one_group = try_groups(1000, &[1000], Some(MAPS_ONE), |_| {
        unreachable!("no other group")
    });
    assert!(
        matches!(one_group, Tried::Lacks(Lack::NoOtherGroup)),
        "{one_group:?}"
    );

    let unmapped = try_groups(1000, &[1000, 65534], Some(MAPS_ONE), |_| Err(invalid()));
    assert!(
        matches!(&unmapped, Tried::Lacks(Lack::Unmapped(groups)) if *groups == [65534]),
        "{unmapped:?}"
    );

    let mapped = try_groups(1000, &[1000, 100], Some(MAPS_ALL), |_| Err(not_permitted()));
    assert!(
        matches!(&mapped, Tried::Lacks(Lack::Refused { group: 100, .. })),
        "{mapped:?}"
    );

    let unreadable_map = try_groups(1000, &[1000, 100], None, |_| Err(not_permitted()));
    assert!(
        matches!(
            &unreadable_map,
            Tried::Lacks(Lack::Refused { group: 100, .. })
        ),
        "{unreadable_map:?}"
    );

    // One group the namespace leaves out and one it maps: the namespace is not the whole reason.
    let mixed = try_groups(1000, &[1000, 65534, 5], Some("1000 0 1\n5 5 1\n"), |_| {
        Err(not_permitted())
    });
    assert!(
        matches!(&mixed, Tried::Lacks(Lack::Refused { group: 65534, .. })),
        "{mixed:?}"
    );

    // The reasons differ, so a stood-down line says which.
    let reasons: Vec<String> = [Lack::NoOtherGroup, Lack::Unmapped(vec![65534])]
        .iter()
        .map(Lack::reason)
        .collect();
    assert_ne!(reasons[0], reasons[1]);
    assert!(reasons[1].contains("65534"), "{}", reasons[1]);
}

/// An answer of the host that is no refusal fails the case, at the first group it came for, and
/// does not become a stand-down.
#[test]
fn an_answer_that_is_no_refusal_fails_the_case_and_is_not_a_stand_down() {
    // A read-only file system, a path that cannot be reached (`EACCES`, which reads as permission
    // denied like `EPERM` does), and an error that carries no error number.
    let answers: [fn() -> io::Error; 3] = [
        || io::Error::from_raw_os_error(30),
        || io::Error::from_raw_os_error(13),
        || io::Error::new(io::ErrorKind::PermissionDenied, "no number"),
    ];
    for answer in answers {
        let asked = RefCell::new(Vec::new());
        let tried = try_groups(1000, &[1000, 65534, 100], Some(MAPS_ONE), |group| {
            asked.borrow_mut().push(group);
            Err(answer())
        });
        assert!(
            matches!(tried, Tried::Failed { group: 65534, .. }),
            "{tried:?}"
        );
        assert_eq!(*asked.borrow(), [65534], "no later group is tried");
        assert!(matches!(
            settle_given(tried, None),
            Settled::Fail(message) if message.contains("65534")
        ));
    }
}

/// The groups to try are listed once each, and the process's effective group is among them even
/// where its supplementary groups leave it out.
#[test]
fn the_groups_to_try_are_listed_once_and_include_the_effective_group() {
    assert_eq!(candidate_groups(&[100, 1000, 100], 5), [100, 1000, 5]);
    assert_eq!(candidate_groups(&[100, 5], 5), [100, 5]);
    assert_eq!(candidate_groups(&[], 7), [7]);
}

/// A group map names a group when one of its lines does, whatever the padding of its fields, and a
/// line that does not read as three numbers names none.
#[test]
fn a_group_map_names_the_groups_its_lines_cover() {
    assert!(!group_is_left_out(MAPS_ALL, 65534));
    assert!(!group_is_left_out(MAPS_ONE, 1000));
    assert!(group_is_left_out(MAPS_ONE, 65534));
    assert!(group_is_left_out(MAPS_ONE, 999));
    assert!(group_is_left_out("1000 0\nnot numbers here\n", 1000));
    assert!(!group_is_left_out("0 0 5\n100 100 10\n", 105));
    assert!(group_is_left_out("0 0 5\n100 100 10\n", 110));
}

/// A run that requires a second group fails where a case would stand down, and says which variable
/// and why; any other run stands down for the reason.
#[test]
fn a_run_that_requires_a_second_group_fails_where_the_case_would_stand_down() {
    let lacks = || Tried::Lacks(Lack::NoOtherGroup);
    let reason = Lack::NoOtherGroup.reason();
    assert_eq!(
        settle_given(lacks(), None),
        Settled::StandDown(reason.clone())
    );
    match settle_given(lacks(), Some(OsStr::new("1"))) {
        Settled::Fail(message) => {
            assert!(message.contains(REQUIRE_VARIABLE), "{message}");
            assert!(message.contains(&reason), "{message}");
        }
        other => panic!("a run that requires a second group read {other:?}"),
    }
}

/// What a child of the case below runs: a case on a host that gives no second group, which stands
/// down where the run does not require one and fails where it does.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_host_that_gives_no_second_group() {
    assert_eq!(settle(Tried::Lacks(Lack::NoOtherGroup)), None);
}

/// A case that stands down writes one line with its whole name and the reason, which a plain run
/// shows, and a run that requires a second group fails the case instead.
#[test]
fn a_case_that_lacks_a_second_group_says_why_in_one_line_and_a_required_one_fails() {
    let program = std::env::current_exe().expect("this test program's path");
    let fixture = concat!(
        module_path!(),
        "::the_fixture_of_a_host_that_gives_no_second_group"
    );

    let optional = run_fixture_as(&program, fixture, &[(REQUIRE_VARIABLE, None)]);
    assert!(optional.passed, "{}", optional.log);
    let line = format!(
        "stood down the_fixture_of_a_host_that_gives_no_second_group: {}\n",
        Lack::NoOtherGroup.reason()
    );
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
        &[(REQUIRE_VARIABLE, Some(OsStr::new("1")))],
    );
    assert!(!required.passed, "{}", required.log);
    assert!(required.log.contains(REQUIRE_VARIABLE), "{}", required.log);
    assert!(!required.log.contains("stood down "), "{}", required.log);
}
