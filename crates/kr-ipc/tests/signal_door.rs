//! The signal door's checks, decided by values.
//!
//! Every case hands the door a closure that records the call it is given and sends nothing. The
//! caller's own numbers are given, not read: process 40, group 41, session 42, and a parent 17 in
//! group 18. The number a case sends is 4001 unless it says another.
//!
//! The text of this program and of the two files it includes is checked first by every case, so
//! that the claim that nothing here can send holds for the whole program.
#![cfg(unix)]

use std::cell::RefCell;
use std::process::{Command, Stdio};

use kr_ipc::signal::testing::{
    Own, to_group_live, to_group_with, to_process_live, to_process_with,
};
use kr_ipc::signal::{Reason, Sent, Signal, SignalError, Target};
use rustix::io::Errno;

#[path = "support/container_facts_door.rs"]
mod container_facts_door;
#[path = "support/signal_text.rs"]
mod signal_text;

use container_facts_door::{ContainedId, Fact, Inputs, Met, Role, facts_of, meet_helper};

/// Checks the text of this program and of the files it includes.
fn text_guard() {
    signal_text::text_guard(
        "D",
        &[
            ("tests/signal_door.rs", include_str!("signal_door.rs")),
            (
                "tests/support/signal_text.rs",
                include_str!("support/signal_text.rs"),
            ),
            (
                "tests/support/container_facts_door.rs",
                include_str!("support/container_facts_door.rs"),
            ),
        ],
    );
}

const TOO_LOW: &str = "this door does not accept a number of 1 or less";
const OWN_GROUP: &str = "it is the group this process runs in";
const OWN_GROUP_UNREADABLE: &str = "this process's own group could not be read";
const SESSION_NUMBER: &str = "its number is the number of the session this process runs in";
const OWN_SESSION_UNREADABLE: &str = "this process's own session could not be read";
const PARENT_NUMBER: &str = "its number is the number of the parent of this process";
const PARENT_GROUP: &str = "it is the group of the parent of this process";
const PARENT_GROUP_UNREADABLE: &str = "the group of the parent of this process could not be read";
const IT_SELF: &str = "it is this process itself";
const PARENT_PROCESS: &str = "it is the parent of this process";
const GROUP_NUMBER: &str = "its number is the number of the group this process runs in";
const PARENT_GROUP_NUMBER: &str =
    "its number is the number of the group of the parent of this process";

type Calls = Vec<(i32, Signal)>;
type Answer = Result<Sent, SignalError>;

/// This process as the cases below give it: process 40, group 41, session 42, parent 17 whose group
/// reads 18.
fn own() -> Own {
    Own::injected(40, 41, 42, Some((17, 18, 17)))
}

/// Sends `signal` to the group `number` through a send that records its call and answers `outcome`.
fn group_with(
    own: &Own,
    number: i32,
    signal: Signal,
    outcome: rustix::io::Result<()>,
) -> (Answer, Calls) {
    let calls = RefCell::new(Vec::new());
    let answer = to_group_with(number, signal, own, |sent, how| {
        calls.borrow_mut().push((sent, how));
        outcome
    });
    (answer, calls.into_inner())
}

/// Sends `signal` to the process `number` through a send that records its call and answers
/// `outcome`.
fn process_with(
    own: &Own,
    number: i32,
    signal: Signal,
    outcome: rustix::io::Result<()>,
) -> (Answer, Calls) {
    let calls = RefCell::new(Vec::new());
    let answer = to_process_with(number, signal, own, |sent, how| {
        calls.borrow_mut().push((sent, how));
        outcome
    });
    (answer, calls.into_inner())
}

/// The group `number` is refused for `reason`, with this sentence, and nothing is sent.
fn group_refused(own: &Own, number: i32, reason: Reason, tail: &str) {
    let (answer, calls) = group_with(own, number, Signal::URG, Ok(()));
    let Err(SignalError::Refused(refused)) = &answer else {
        panic!("group {number} was not refused: {answer:?}");
    };
    assert_eq!(refused.target(), Target::Group);
    assert_eq!(refused.number(), i64::from(number));
    assert_eq!(refused.reason(), reason, "group {number}");
    assert_eq!(
        refused.to_string(),
        format!("refused to signal process group {number}: {tail}")
    );
    assert!(calls.is_empty(), "nothing was sent: {calls:?}");
}

/// The process `number` is refused for `reason`, with this sentence, and nothing is sent.
fn process_refused(own: &Own, number: i32, reason: Reason, tail: &str) {
    let (answer, calls) = process_with(own, number, Signal::URG, Ok(()));
    let Err(SignalError::Refused(refused)) = &answer else {
        panic!("process {number} was not refused: {answer:?}");
    };
    assert_eq!(refused.target(), Target::Process);
    assert_eq!(refused.number(), i64::from(number));
    assert_eq!(refused.reason(), reason, "process {number}");
    assert_eq!(
        refused.to_string(),
        format!("refused to signal process {number}: {tail}")
    );
    assert!(calls.is_empty(), "nothing was sent: {calls:?}");
}

/// The group `number` passes, and the send is called once with that number and the signal.
fn group_passes(own: &Own, number: i32) {
    let (answer, calls) = group_with(own, number, Signal::URG, Ok(()));
    assert_eq!(answer, Ok(Sent::Delivered), "group {number}");
    assert_eq!(calls, [(number, Signal::URG)]);
}

/// The process `number` passes, and the send is called once with that number and the signal.
fn process_passes(own: &Own, number: i32) {
    let (answer, calls) = process_with(own, number, Signal::URG, Ok(()));
    assert_eq!(answer, Ok(Sent::Delivered), "process {number}");
    assert_eq!(calls, [(number, Signal::URG)]);
}

#[test]
fn d1_a_group_of_one_or_less_is_refused_first() {
    text_guard();
    for number in [1, 0, -1, -5, i32::MIN] {
        group_refused(&own(), number, Reason::TooLow, TOO_LOW);
    }
    // The first refusal decides: a number of 1 or less is refused for it even when the caller's
    // own numbers could not be read.
    let unreadable = Own::injected(40, -1, -1, Some((17, -1, 17)));
    group_refused(&unreadable, 1, Reason::TooLow, TOO_LOW);
}

#[test]
fn d2_a_process_of_one_or_less_is_refused_first() {
    text_guard();
    for number in [1, 0, -1, -5, i32::MIN] {
        process_refused(&own(), number, Reason::TooLow, TOO_LOW);
    }
    let unreadable = Own::injected(40, -1, -1, Some((17, -1, 17)));
    process_refused(&unreadable, 1, Reason::TooLow, TOO_LOW);
}

#[test]
fn d3_to_d6_a_group_is_refused_for_the_number_it_shares_with_this_process() {
    text_guard();
    group_refused(&own(), 41, Reason::OwnGroup, OWN_GROUP);
    group_refused(&own(), 42, Reason::OwnSession, SESSION_NUMBER);
    group_refused(&own(), 17, Reason::Parent, PARENT_NUMBER);
    group_refused(&own(), 18, Reason::ParentGroup, PARENT_GROUP);
}

#[test]
fn d7_a_group_is_refused_by_the_first_check_that_applies() {
    text_guard();
    // The group and the session of this process are one number: it is the group.
    group_refused(
        &Own::injected(40, 41, 41, Some((17, 18, 17))),
        41,
        Reason::OwnGroup,
        OWN_GROUP,
    );
    // The parent's number is this process's session: it is the session.
    group_refused(
        &Own::injected(40, 41, 42, Some((42, 18, 42))),
        42,
        Reason::OwnSession,
        SESSION_NUMBER,
    );
}

#[test]
fn d8_a_group_is_refused_when_a_number_to_compare_with_could_not_be_read() {
    text_guard();
    group_refused(
        &Own::injected(40, -1, 42, Some((17, 18, 17))),
        4001,
        Reason::OwnGroupUnreadable,
        OWN_GROUP_UNREADABLE,
    );
    group_refused(
        &Own::injected(40, 41, -1, Some((17, 18, 17))),
        4001,
        Reason::OwnSessionUnreadable,
        OWN_SESSION_UNREADABLE,
    );
    group_refused(
        &Own::injected(40, 41, 42, Some((17, -1, 17))),
        4001,
        Reason::ParentGroupUnreadable,
        PARENT_GROUP_UNREADABLE,
    );
    // An earlier check decides first: the group is this process's own though the parent's group
    // could not be read.
    group_refused(
        &Own::injected(40, 41, 42, Some((17, -1, 17))),
        41,
        Reason::OwnGroup,
        OWN_GROUP,
    );
}

#[test]
fn d9_a_group_outside_this_namespace_equals_no_number() {
    text_guard();
    group_passes(&Own::injected(40, 0, 42, Some((17, 18, 17))), 4001);
    group_passes(&Own::injected(40, 41, 0, Some((17, 18, 17))), 4001);
    group_passes(&Own::injected(40, 41, 42, Some((17, 0, 17))), 4001);
}

#[test]
fn d10_a_parent_outside_this_namespace_adds_no_check() {
    text_guard();
    group_passes(&Own::injected(40, 41, 42, None), 4001);
}

#[test]
fn d11_a_parent_that_is_process_one_has_no_exception() {
    text_guard();
    group_refused(
        &Own::injected(40, 41, 42, Some((1, -1, 1))),
        4001,
        Reason::ParentGroupUnreadable,
        PARENT_GROUP_UNREADABLE,
    );
    group_passes(&Own::injected(40, 41, 42, Some((1, 1, 1))), 4001);
    group_passes(&Own::injected(40, 41, 42, Some((1, 0, 1))), 4001);
}

#[test]
fn d12_a_group_that_passes_is_sent_the_number_given_with_each_signal() {
    text_guard();
    for number in [4001, 2] {
        for signal in [Signal::URG, Signal::CONT, Signal::WINCH] {
            let (answer, calls) = group_with(&own(), number, signal, Ok(()));
            assert_eq!(answer, Ok(Sent::Delivered));
            assert_eq!(calls, [(number, signal)]);
        }
    }
}

#[test]
fn d13_the_answer_of_a_group_send_says_what_the_system_said() {
    text_guard();
    let (answer, calls) = group_with(&own(), 4001, Signal::URG, Err(Errno::SRCH));
    assert_eq!(answer, Ok(Sent::Gone));
    assert_eq!(calls.len(), 1);
    let (answer, _) = group_with(&own(), 4001, Signal::URG, Err(Errno::PERM));
    assert_eq!(answer, Err(SignalError::Failed(Errno::PERM)));
    assert_eq!(
        answer.expect_err("the send failed").to_string(),
        Errno::PERM.to_string()
    );
    let (answer, _) = group_with(&own(), 4001, Signal::URG, Err(Errno::INVAL));
    assert_eq!(answer, Err(SignalError::Failed(Errno::INVAL)));
    let (answer, _) = group_with(&own(), 4001, Signal::URG, Ok(()));
    assert_eq!(answer, Ok(Sent::Delivered));
}

#[test]
fn d14_the_answer_of_a_process_send_says_what_the_system_said() {
    text_guard();
    let (answer, calls) = process_with(&own(), 4001, Signal::URG, Err(Errno::SRCH));
    assert_eq!(answer, Ok(Sent::Gone));
    assert_eq!(calls.len(), 1);
    let (answer, _) = process_with(&own(), 4001, Signal::URG, Err(Errno::PERM));
    assert_eq!(answer, Err(SignalError::Failed(Errno::PERM)));
    assert_eq!(
        answer.expect_err("the send failed").to_string(),
        Errno::PERM.to_string()
    );
    let (answer, _) = process_with(&own(), 4001, Signal::URG, Err(Errno::INVAL));
    assert_eq!(answer, Err(SignalError::Failed(Errno::INVAL)));
    let (answer, _) = process_with(&own(), 4001, Signal::URG, Ok(()));
    assert_eq!(answer, Ok(Sent::Delivered));
}

#[test]
fn d15_a_process_is_refused_for_each_number_it_shares_with_this_process() {
    text_guard();
    process_refused(&own(), 40, Reason::ItSelf, IT_SELF);
    process_refused(&own(), 42, Reason::SessionLeader, SESSION_NUMBER);
    process_refused(&own(), 17, Reason::Parent, PARENT_PROCESS);
    process_refused(&own(), 41, Reason::OwnGroupLeader, GROUP_NUMBER);
    process_refused(&own(), 18, Reason::ParentGroupLeader, PARENT_GROUP_NUMBER);
    process_refused(&own(), 1, Reason::TooLow, TOO_LOW);
    process_refused(
        &Own::injected(40, 41, -1, Some((17, 18, 17))),
        4001,
        Reason::OwnSessionUnreadable,
        OWN_SESSION_UNREADABLE,
    );
    process_refused(
        &Own::injected(40, -1, 42, Some((17, 18, 17))),
        4001,
        Reason::OwnGroupUnreadable,
        OWN_GROUP_UNREADABLE,
    );
    process_refused(
        &Own::injected(40, 41, 42, Some((17, -1, 17))),
        4001,
        Reason::ParentGroupUnreadable,
        PARENT_GROUP_UNREADABLE,
    );
}

#[test]
fn d16_a_process_is_refused_by_the_first_check_that_applies() {
    text_guard();
    // This process is its own session: it is itself, before it is the session.
    process_refused(
        &Own::injected(40, 41, 40, Some((17, 18, 17))),
        40,
        Reason::ItSelf,
        IT_SELF,
    );
    // The parent's number is the session's: it is the session.
    process_refused(
        &Own::injected(40, 41, 42, Some((42, 18, 42))),
        42,
        Reason::SessionLeader,
        SESSION_NUMBER,
    );
    // The own group could not be read: the number is still the session's.
    process_refused(
        &Own::injected(40, -1, 42, Some((17, 18, 17))),
        42,
        Reason::SessionLeader,
        SESSION_NUMBER,
    );
}

#[test]
fn d17_a_process_in_a_group_outside_this_namespace_equals_no_number() {
    text_guard();
    process_passes(&Own::injected(40, 0, 42, Some((17, 18, 17))), 4001);
    process_passes(&Own::injected(40, 41, 0, Some((17, 18, 17))), 4001);
    process_passes(&Own::injected(40, 41, 42, Some((17, 0, 17))), 4001);
}

#[test]
fn d18_a_process_checks_a_parent_as_a_group_does() {
    text_guard();
    process_passes(&Own::injected(40, 41, 42, None), 4001);
    process_refused(
        &Own::injected(40, 41, 42, Some((1, -1, 1))),
        4001,
        Reason::ParentGroupUnreadable,
        PARENT_GROUP_UNREADABLE,
    );
    process_passes(&Own::injected(40, 41, 42, Some((17, 18, 17))), 4001);
    process_passes(&Own::injected(40, 41, 42, Some((1, 1, 1))), 4001);
}

#[test]
fn d19_a_process_that_passes_is_sent_the_number_given_with_each_signal() {
    text_guard();
    for number in [4001, 2] {
        for signal in [Signal::URG, Signal::CONT, Signal::WINCH] {
            let (answer, calls) = process_with(&own(), number, signal, Ok(()));
            assert_eq!(answer, Ok(Sent::Delivered));
            assert_eq!(calls, [(number, signal)]);
        }
    }
}

/// The live forms read this process's own numbers and refuse them. The send is a recorder, so
/// nothing is sent.
#[test]
fn d20_the_live_forms_refuse_this_process_and_its_group() {
    text_guard();
    let group = Own::read()
        .group()
        .number()
        .expect("this process's group is a number");
    assert!(group > 1, "this process's group is above 1: {group}");
    let calls = RefCell::new(Vec::<(i32, Signal)>::new());
    let answer = to_group_live(
        i32::try_from(group).expect("a group number fits"),
        Signal::URG,
        |sent, how| {
            calls.borrow_mut().push((sent, how));
            Ok(())
        },
    );
    let Err(SignalError::Refused(refused)) = &answer else {
        panic!("this process's group was not refused: {answer:?}");
    };
    assert_eq!(refused.reason(), Reason::OwnGroup);
    assert_ne!(refused.reason(), Reason::Parent);
    let answer = to_process_live(
        i32::try_from(std::process::id()).expect("a process number fits"),
        Signal::URG,
        |sent, how| {
            calls.borrow_mut().push((sent, how));
            Ok(())
        },
    );
    let Err(SignalError::Refused(refused)) = &answer else {
        panic!("this process was not refused: {answer:?}");
    };
    assert_eq!(refused.reason(), Reason::ItSelf);
    assert_ne!(refused.reason(), Reason::Parent);
    assert!(calls.borrow().is_empty(), "nothing was sent");
}

/// A target of 0 is refused first, by both forms and with the door's words, whatever the caller's
/// own numbers read: to a send of a signal 0 means the caller's own group, and a held 0 is never
/// turned into a reading.
#[test]
fn d23_a_target_of_zero_is_refused_first_by_both_forms() {
    text_guard();
    let unreadable = Own::injected(40, -1, -1, Some((17, -1, 17)));
    let outside = Own::injected(40, 0, 0, Some((17, 0, 17)));
    for caller in [own(), unreadable, outside] {
        group_refused(&caller, 0, Reason::TooLow, TOO_LOW);
        process_refused(&caller, 0, Reason::TooLow, TOO_LOW);
    }
}

/// A negative target is refused first, by both forms and with the door's words, whatever the
/// caller's own numbers read: a negative number to a send of a signal names a group or every
/// process, and a held one is never turned into a reading.
#[test]
fn d24_a_negative_target_is_refused_first_by_both_forms() {
    text_guard();
    let unreadable = Own::injected(40, -1, -1, Some((17, -1, 17)));
    for caller in [own(), unreadable] {
        for number in [-1, -2, -41, i32::MIN] {
            group_refused(&caller, number, Reason::TooLow, TOO_LOW);
            process_refused(&caller, number, Reason::TooLow, TOO_LOW);
        }
    }
}

/// The largest number the door can be given is `i32::MAX`, and it passes: the send is called once
/// with that number. A process number that a caller holds as an unsigned number and that is above
/// `i32::MAX` has no form here by `try_from`, and its `as` cast is negative and is refused as too
/// low.
#[test]
fn d25_the_largest_number_the_door_takes_passes_and_a_larger_one_has_no_form() {
    text_guard();
    group_passes(&own(), i32::MAX);
    process_passes(&own(), i32::MAX);
    let above = i32::MAX.cast_unsigned() + 1;
    assert!(i32::try_from(above).is_err(), "no door form for {above}");
    assert!(
        i32::try_from(u32::MAX).is_err(),
        "no door form for u32::MAX"
    );
    for held in [above, u32::MAX] {
        let wrapped = held.cast_signed();
        assert!(wrapped < 0, "the cast of {held} is negative");
        group_refused(&own(), wrapped, Reason::TooLow, TOO_LOW);
        process_refused(&own(), wrapped, Reason::TooLow, TOO_LOW);
    }
}

/// What a role that has every fact reads, in the tool: the first process is the tool, and the
/// first process's group and session read 1.
fn present(role: Role) -> Inputs {
    let (group, session, process, parent) = match role {
        Role::Test => (7, 7, 7, 1),
        Role::Helper => (9, 5, 9, 5),
    };
    Inputs {
        linux: true,
        pid_1_name: Some("bwrap".to_owned()),
        contained_id: Some(ContainedId {
            read_only: true,
            text: "policy-sha256=abc123\nrole=probe\n".to_owned(),
        }),
        expected_hash: Some("abc123".to_owned()),
        pid_1_groups: Some((1, 1)),
        group: Some(group),
        session: Some(session),
        process,
        parent,
    }
}

#[test]
fn d21_each_fact_that_is_missing_names_itself_for_each_role() {
    text_guard();
    for role in [Role::Test, Role::Helper] {
        assert_eq!(facts_of(&present(role), role), Ok(()), "{role:?}");
        let missing = |change: &dyn Fn(&mut Inputs)| {
            let mut inputs = present(role);
            change(&mut inputs);
            facts_of(&inputs, role)
        };
        assert_eq!(missing(&|i| i.linux = false), Err(Fact::Platform));
        assert_eq!(missing(&|i| i.pid_1_name = None), Err(Fact::Pid1Name));
        assert_eq!(
            missing(&|i| i.pid_1_name = Some("systemd".to_owned())),
            Err(Fact::Pid1Name)
        );
        assert_eq!(missing(&|i| i.contained_id = None), Err(Fact::ContainedId));
        assert_eq!(
            missing(&|i| i.contained_id.as_mut().expect("present").read_only = false),
            Err(Fact::ContainedId)
        );
        assert_eq!(
            missing(&|i| i.contained_id.as_mut().expect("present").text = "role=probe\n".to_owned()),
            Err(Fact::ContainedId)
        );
        assert_eq!(
            missing(&|i| i.expected_hash = Some("def456".to_owned())),
            Err(Fact::ContainedId)
        );
        assert_eq!(missing(&|i| i.expected_hash = None), Err(Fact::ContainedId));
        assert_eq!(missing(&|i| i.pid_1_groups = None), Err(Fact::Pid1Groups));
        assert_eq!(
            missing(&|i| i.pid_1_groups = Some((1, 0))),
            Err(Fact::Pid1Groups)
        );
        assert_eq!(
            missing(&|i| i.pid_1_groups = Some((0, 1))),
            Err(Fact::Pid1Groups)
        );
        // The checks keep their order: the first fact that is missing is the one named.
        assert_eq!(
            missing(&|i| {
                i.linux = false;
                i.pid_1_name = None;
                i.pid_1_groups = None;
            }),
            Err(Fact::Platform)
        );
        assert_eq!(
            missing(&|i| {
                i.pid_1_name = None;
                i.contained_id = None;
            }),
            Err(Fact::Pid1Name)
        );
        assert_eq!(
            missing(&|i| {
                i.contained_id = None;
                i.pid_1_groups = None;
            }),
            Err(Fact::ContainedId)
        );
    }
}

#[test]
fn d21_the_test_role_needs_its_three_numbers_to_be_one_and_its_parent_to_be_the_first_process() {
    text_guard();
    let with = |group, session, process, parent| {
        let mut inputs = present(Role::Test);
        inputs.group = group;
        inputs.session = session;
        inputs.process = process;
        inputs.parent = parent;
        facts_of(&inputs, Role::Test)
    };
    // Each pair of the three numbers made unequal in turn, the third equal to one of the two.
    assert_eq!(with(Some(7), Some(7), 8, 1), Err(Fact::OwnNumbers));
    assert_eq!(with(Some(7), Some(8), 7, 1), Err(Fact::OwnNumbers));
    assert_eq!(with(Some(8), Some(7), 7, 1), Err(Fact::OwnNumbers));
    assert_eq!(with(None, Some(7), 7, 1), Err(Fact::OwnNumbers));
    assert_eq!(with(Some(7), None, 7, 1), Err(Fact::OwnNumbers));
    assert_eq!(with(Some(7), Some(7), 7, 5), Err(Fact::ParentIs1));
    // The numbers are checked before the parent.
    assert_eq!(with(Some(7), Some(8), 7, 5), Err(Fact::OwnNumbers));
    assert_eq!(with(Some(7), Some(7), 7, 1), Ok(()));
}

#[test]
fn d21_the_helper_needs_its_own_group_its_parents_session_and_a_parent_that_is_not_the_first() {
    text_guard();
    let with = |group, session, process, parent| {
        let mut inputs = present(Role::Helper);
        inputs.group = group;
        inputs.session = session;
        inputs.process = process;
        inputs.parent = parent;
        facts_of(&inputs, Role::Helper)
    };
    // Each condition fails alone, so that no check is carried by another.
    assert_eq!(with(Some(8), Some(5), 9, 5), Err(Fact::HelperNumbers));
    assert_eq!(with(Some(9), Some(6), 9, 5), Err(Fact::HelperNumbers));
    assert_eq!(with(Some(9), Some(1), 9, 1), Err(Fact::HelperNumbers));
    assert_eq!(with(None, Some(5), 9, 5), Err(Fact::HelperNumbers));
    assert_eq!(with(Some(9), None, 9, 5), Err(Fact::HelperNumbers));
    assert_eq!(with(Some(9), Some(5), 9, 5), Ok(()));
    // Each role's numbers fail the other role's check.
    assert_eq!(
        facts_of(&present(Role::Helper), Role::Test),
        Err(Fact::OwnNumbers)
    );
    assert_eq!(
        facts_of(&present(Role::Test), Role::Helper),
        Err(Fact::HelperNumbers)
    );
}

#[test]
fn d21_a_helper_that_stops_is_met_as_a_stop_and_any_other_failure_as_a_failure() {
    text_guard();
    let names = [
        (Fact::Platform, "platform"),
        (Fact::Pid1Name, "pid-1-name"),
        (Fact::ContainedId, "contained-id"),
        (Fact::Pid1Groups, "pid-1-groups"),
        (Fact::OwnNumbers, "own-numbers"),
        (Fact::ParentIs1, "parent-is-1"),
        (Fact::HelperNumbers, "helper-numbers"),
    ];
    for (fact, name) in names {
        assert_eq!(fact.name(), name);
        let line = format!("signal_door_real: stopped, not inside the containment tool: {name}\n");
        assert_eq!(meet_helper(78, &line), Met::Stop(fact));
        assert!(matches!(meet_helper(78, ""), Met::Failed(_)));
        assert!(matches!(
            meet_helper(78, &format!("{line}{line}")),
            Met::Failed(_)
        ));
        assert!(matches!(
            meet_helper(78, &format!("note\n{line}")),
            Met::Failed(_)
        ));
        for code in [1, 2, 77, 79, 101, -1] {
            assert!(
                matches!(meet_helper(code, &line), Met::Failed(_)),
                "code {code}"
            );
        }
    }
    assert_eq!(meet_helper(0, ""), Met::Passed);
}

const D22_CHILD: &str = "d22_the_child_that_meets_a_wrong_identity_stops";

/// The child of d22: it meets facts that cannot all hold, because the hash it is given is wrong,
/// and stops. Run alone, it ends the whole test program with exit 78, so an ordinary run does not
/// reach it.
#[test]
#[ignore = "runs only as the child that d22 starts, by its exact name"]
fn d22_the_child_that_meets_a_wrong_identity_stops() {
    text_guard();
    container_facts_door::require_container(Role::Test);
    panic!("the facts held with a wrong identity hash");
}

#[test]
fn d22_a_program_outside_the_tool_stops_with_the_stop_line_and_exit_78() {
    text_guard();
    let output = Command::new(std::env::current_exe().expect("this program"))
        .args(["--ignored", "--exact", D22_CHILD])
        .env("KR_CONTAINED_HASH", "0".repeat(64))
        .env_remove("RUST_TEST_NOCAPTURE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("runs this program again");
    assert_eq!(output.status.code(), Some(78));
    // The first fact that fails here: not Linux, then a first process that is not the tool, then
    // the tool's identity, which no run outside the tool has.
    let first = std::fs::read_to_string("/proc/1/comm").ok();
    let fact = if !cfg!(target_os = "linux") {
        "platform"
    } else if first.as_deref().map(str::trim) != Some("bwrap") {
        "pid-1-name"
    } else {
        "contained-id"
    };
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("signal_door_real: stopped, not inside the containment tool: {fact}\n")
    );
}
