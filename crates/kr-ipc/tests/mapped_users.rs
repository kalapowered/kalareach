//! The users a case names on a file's list, and what a case does where the host maps too few.
//!
//! Whether the host takes the list is a function of the user map and of the first user the list
//! names, so these cases show it without a host that lacks users. A case that needs the run's
//! environment to differ puts its assertions in a fixture that a child of the case runs, because a
//! test program cannot change its own environment.
#![cfg(unix)]

use std::ffi::OsStr;
use std::path::Path;

use kr_ipc::testing::account_launchd::run_fixture_as;
use kr_ipc::testing::mapped_users::{
    REQUIRE_VARIABLE, Read, Settled, first_user_left_out, settle, settle_given, user_is_mapped,
    users_where_possible_at,
};

/// A host that maps the whole range, and one that maps its own user alone.
const MAPS_ALL: &str = "         0          0 4294967295\n";
const MAPS_ONE: &str = "      1000          0          1\n";

/// The owner of the file in the cases below, and how many users the list names above it.
const OWNER: u32 = 1000;
const USERS: u32 = 40;

/// A map names an id when one of its lines does, whatever the padding of its fields, and a line that
/// does not read as three numbers names none.
#[test]
fn a_map_names_the_ids_its_lines_cover() {
    assert!(user_is_mapped(MAPS_ALL, 65534));
    assert!(user_is_mapped(MAPS_ONE, 1000));
    assert!(!user_is_mapped(MAPS_ONE, 65534));
    assert!(!user_is_mapped(MAPS_ONE, 999));
    assert!(!user_is_mapped(MAPS_ONE, 1001));
    assert!(!user_is_mapped("1000 0\nnot numbers here\n", 1000));
    assert!(!user_is_mapped("1000 0 x\n", 1000));
    assert!(!user_is_mapped("x 0 1\n", 1000));
    assert!(!user_is_mapped("", 1000));
    assert!(user_is_mapped("0 0 5\n100 100 10\n", 105));
    assert!(!user_is_mapped("0 0 5\n100 100 10\n", 110));
    assert!(!user_is_mapped("0 0 5\n100 100 10\n", 5));
}

/// A map that holds every user the list names, above the owner, leaves none out.
#[test]
fn a_map_that_holds_all_forty_users_above_the_owner_leaves_none_out() {
    assert_eq!(first_user_left_out(MAPS_ALL, OWNER, USERS), None);
    // One line from the owner to the fortieth user above it, and not one id more.
    assert_eq!(first_user_left_out("1000 0 41\n", OWNER, USERS), None);
    // The owner's own id is not one of the forty, so a map that starts above it holds them too.
    assert_eq!(first_user_left_out("1001 1 40\n", OWNER, USERS), None);
}

/// A map that stops one id short leaves out that id, and says it is the first.
#[test]
fn a_map_that_stops_one_user_short_leaves_out_that_user() {
    assert_eq!(first_user_left_out("1000 0 40\n", OWNER, USERS), Some(1040));
    assert_eq!(
        first_user_left_out("1000 0 41\n", OWNER, USERS + 1),
        Some(1041)
    );
}

/// A map that names one id, the owner's, leaves out every user the list names above it.
#[test]
fn a_map_that_names_one_user_leaves_out_the_first_user_above_the_owner() {
    assert_eq!(first_user_left_out(MAPS_ONE, OWNER, USERS), Some(1001));
}

/// The forty users may cross the end of one line of the map into the next, in whatever order the
/// lines stand, and a gap between the lines leaves out the first id in it.
#[test]
fn forty_users_that_cross_the_end_of_one_line_into_the_next_are_all_held() {
    assert_eq!(
        first_user_left_out("1000 0 21\n1021 21 20\n", OWNER, USERS),
        None
    );
    assert_eq!(
        first_user_left_out("1021 21 20\n1000 0 21\n", OWNER, USERS),
        None
    );
    assert_eq!(
        first_user_left_out("1000 0 21\n1022 22 19\n", OWNER, USERS),
        Some(1021)
    );
}

/// Padded fields are read, and a line that does not read as three numbers holds no user.
#[test]
fn padded_fields_are_read_and_lines_that_are_not_three_numbers_hold_no_user() {
    assert_eq!(
        first_user_left_out("      1000          0         41\n", OWNER, USERS),
        None
    );
    for map in [
        "1000 0\n",
        "1000 0 x\n",
        "x 0 41\n",
        "not numbers here\n",
        "",
    ] {
        assert_eq!(
            first_user_left_out(map, OWNER, USERS),
            Some(1001),
            "the map {map:?}"
        );
    }
}

/// An owner whose id plus the users above it would not fit in 32 bits is not a sum that wraps: the
/// ids past the top of the range are left out, and the first of them is named.
#[test]
fn a_sum_past_the_top_of_the_range_is_left_out_and_does_not_overflow() {
    assert_eq!(
        first_user_left_out(MAPS_ALL, u32::MAX, USERS),
        Some(u64::from(u32::MAX) + 1)
    );
    assert_eq!(
        first_user_left_out(MAPS_ALL, u32::MAX - 20, USERS),
        Some(u64::from(u32::MAX))
    );
}

/// A host that maps the users goes on, whether or not the run requires them.
#[test]
fn a_host_that_maps_the_users_goes_on_whether_or_not_the_run_requires_them() {
    for required in [None, Some(OsStr::new("1"))] {
        assert_eq!(
            settle_given(OWNER, USERS, Read::Map(MAPS_ALL), required),
            Settled::Go
        );
    }
}

/// A host that maps too few stands the case down for a reason that names the first user it leaves
/// out, and a run that requires the users, whatever value the variable holds, even an empty one,
/// fails the case with that reason and the variable.
#[test]
fn a_run_that_requires_the_users_fails_where_the_case_would_stand_down() {
    let reason = match settle_given(OWNER, USERS, Read::Map(MAPS_ONE), None) {
        Settled::StandDown(reason) => reason,
        other => panic!("a host that maps one user read {other:?}"),
    };
    assert!(reason.contains("1001"), "{reason}");
    for required in [OsStr::new("1"), OsStr::new("")] {
        match settle_given(OWNER, USERS, Read::Map(MAPS_ONE), Some(required)) {
            Settled::Fail(message) => {
                assert!(message.contains(REQUIRE_VARIABLE), "{message}");
                assert!(message.contains(&reason), "{message}");
            }
            other => panic!("a run that requires the users read {other:?}"),
        }
    }
}

/// A map that cannot be read is neither a host that maps the users nor one that lacks them: the
/// case fails whether or not the run requires the users, and never stands down.
#[test]
fn a_map_that_cannot_be_read_fails_the_case_whether_or_not_the_run_requires_the_users() {
    for required in [None, Some(OsStr::new("1"))] {
        let read = Read::Unreadable("the file is gone".to_owned());
        match settle_given(OWNER, USERS, read, required) {
            Settled::Fail(message) => assert!(message.contains("the file is gone"), "{message}"),
            other => panic!("an unreadable map read {other:?}"),
        }
    }
}

/// What a child of the cases below runs: a case on a host that maps the users, which goes on.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_host_that_maps_the_users() {
    assert!(
        settle(OWNER, USERS, Read::Map(MAPS_ALL)),
        "the case does not go on where the host maps the users"
    );
}

/// What a child runs: a case on a host that maps one user, which stands down where the run does not
/// require the users and fails where it does.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_host_that_maps_one_user() {
    if !settle(OWNER, USERS, Read::Map(MAPS_ONE)) {
        return;
    }
    panic!("the case's assertions were reached on a host that maps one user");
}

/// What a child runs: a case on a host whose map cannot be read, which fails.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_host_whose_user_map_cannot_be_read() {
    let read = Read::Unreadable("the file is gone".to_owned());
    if !settle(OWNER, USERS, read) {
        return;
    }
    panic!("the case's assertions were reached on a host whose user map cannot be read");
}

/// What a child runs: a case that reads a user map from a file that is not there, which fails.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_user_map_file_that_is_not_there() {
    if !users_where_possible_at(Path::new("/no/such/uid_map"), OWNER, USERS) {
        return;
    }
    panic!("the case's assertions were reached where the user map file is not there");
}

/// What a child runs: a case that reads a user map that holds all forty users from a private file,
/// which goes on.
#[test]
#[ignore = "run by a child of the case that reads what it writes"]
fn the_fixture_of_a_user_map_file_that_holds_the_users() {
    let folder = kr_ipc::testing::PrivateTempDir::create();
    let map = folder.path().join("uid_map");
    std::fs::write(&map, MAPS_ALL).expect("the map is written to the private file");
    assert!(
        users_where_possible_at(&map, OWNER, USERS),
        "the case does not go on where the file's map holds all the users"
    );
}

/// The name of a fixture of this program, whole.
macro_rules! fixture {
    ($name:literal) => {
        concat!(module_path!(), "::", $name)
    };
}

/// A case on a host that maps the users reaches its assertions, with the variable set and unset,
/// and writes no line that says it stood down.
#[test]
fn a_case_on_a_host_that_maps_the_users_reaches_its_assertions() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_host_that_maps_the_users"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(run.passed, "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case on a host that maps one user, with the variable unset, writes one line with its whole name
/// and the reason, and passes.
#[test]
fn a_case_on_a_host_that_maps_one_user_says_why_in_one_line_and_passes() {
    let program = std::env::current_exe().expect("this test program's path");
    let Settled::StandDown(reason) = settle_given(OWNER, USERS, Read::Map(MAPS_ONE), None) else {
        panic!("a host that maps one user does not stand the case down");
    };

    let run = run_fixture_as(
        &program,
        fixture!("the_fixture_of_a_host_that_maps_one_user"),
        &[(REQUIRE_VARIABLE, None)],
    );
    assert!(run.passed, "{}", run.log);
    let line = format!("stood down the_fixture_of_a_host_that_maps_one_user: {reason}\n");
    assert_eq!(run.log.matches(&line).count(), 1, "{}", run.log);
    assert_eq!(run.log.matches("stood down ").count(), 1, "{}", run.log);
}

/// A case on a host that maps one user, with the variable set to any value, even an empty one, fails,
/// and says which variable and why, with no line that says it stood down.
#[test]
fn a_case_on_a_host_that_maps_one_user_fails_where_the_run_requires_the_users() {
    let program = std::env::current_exe().expect("this test program's path");
    let Settled::StandDown(reason) = settle_given(OWNER, USERS, Read::Map(MAPS_ONE), None) else {
        panic!("a host that maps one user does not stand the case down");
    };

    for required in [OsStr::new("1"), OsStr::new("")] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_host_that_maps_one_user"),
            &[(REQUIRE_VARIABLE, Some(required))],
        );
        assert!(!run.passed, "{}", run.log);
        assert!(run.log.contains(REQUIRE_VARIABLE), "{}", run.log);
        assert!(run.log.contains(&reason), "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case on a host whose map cannot be read fails with the variable set and unset, and never writes
/// a line that says it stood down.
#[test]
fn a_case_on_a_host_whose_map_cannot_be_read_fails_and_does_not_stand_down() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_host_whose_user_map_cannot_be_read"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(!run.passed, "{}", run.log);
        assert!(run.log.contains("the file is gone"), "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case that reads its map from a file that holds all forty users goes on, with the variable set
/// and unset, and writes no line that says it stood down.
#[test]
fn a_case_that_reads_a_map_file_that_holds_the_users_reaches_its_assertions() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_user_map_file_that_holds_the_users"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(run.passed, "{}", run.log);
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}

/// A case that reads its map from a file that is not there fails with the variable set and unset,
/// says that the map cannot be read and which file it is, and never writes a line that says it stood
/// down.
#[test]
fn a_case_whose_user_map_file_is_not_there_fails_and_does_not_stand_down() {
    let program = std::env::current_exe().expect("this test program's path");
    for required in [None, Some(OsStr::new("1"))] {
        let run = run_fixture_as(
            &program,
            fixture!("the_fixture_of_a_user_map_file_that_is_not_there"),
            &[(REQUIRE_VARIABLE, required)],
        );
        assert!(!run.passed, "{}", run.log);
        assert!(
            run.log
                .contains("the user map of this process cannot be read: /no/such/uid_map: "),
            "{}",
            run.log
        );
        assert!(!run.log.contains("stood down "), "{}", run.log);
    }
}
