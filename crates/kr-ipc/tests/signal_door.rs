//! The signal door's checks, decided by values.
//!
//! Every case hands the door a closure that records the call it is given and sends nothing. The
//! caller's own numbers are given, not read: process 40, group 41, session 42, and a parent 17 in
//! group 18. The number a case sends is 4001 unless it says another.
//!
//! The text of this program and of the three files it includes is checked first by every case, and a
//! text that holds a form the check refuses fails every case. The check reads words and not
//! meaning: `tests/support/signal_text.rs` says which forms it refuses and which it does not see.
#![cfg(unix)]

use std::cell::{Cell, RefCell};
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::io::{BufRead, BufReader};
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::process::Child;
use std::process::{Command, Stdio};

use kr_ipc::signal::testing::{
    Leads, Own, to_group_live, to_group_with, to_process_live, to_process_with,
};
use kr_ipc::signal::{Reason, Sent, Signal, SignalError, Target};
use rustix::io::Errno;

#[path = "support/container_facts_door.rs"]
mod container_facts_door;
// The reader of tokens that the text check uses; this program calls none of it.
#[path = "support/signal_text.rs"]
mod signal_text;
#[allow(dead_code)]
#[path = "support/source_scan.rs"]
mod source_scan;

use container_facts_door::{ContainedId, Fact, Inputs, Met, Role, facts_of, meet_helper};

/// Checks the text of this program and of the files it includes.
fn text_guard() {
    signal_text::text_guard(
        "signal_door",
        &[
            ("tests/signal_door.rs", include_str!("signal_door.rs")),
            (
                "tests/support/signal_text.rs",
                include_str!("support/signal_text.rs"),
            ),
            (
                "tests/support/source_scan.rs",
                include_str!("support/source_scan.rs"),
            ),
            (
                "tests/support/container_facts_door.rs",
                include_str!("support/container_facts_door.rs"),
            ),
        ],
    );
}

const TOO_LOW: &str = "a number of 1 or less is not accepted";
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
const NOT_GROUP_LEADER: &str = "its number names a thread that does not lead its thread group";
const GROUP_LEADER_UNREADABLE: &str = "whether its number leads its thread group could not be read";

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
    let answer = to_group_with(
        number,
        signal,
        || *own,
        |sent, how| {
            calls.borrow_mut().push((sent, how));
            outcome
        },
    );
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
    let (answer, calls, _) = process_leads(own, number, signal, outcome, Leads::Leader);
    (answer, calls)
}

/// As [`process_with`], with the system's answer about the thread group given, and the numbers it
/// was asked about returned beside the calls the send received.
fn process_leads(
    own: &Own,
    number: i32,
    signal: Signal,
    outcome: rustix::io::Result<()>,
    leads: Leads,
) -> (Answer, Calls, Vec<i32>) {
    let calls = RefCell::new(Vec::new());
    let asked = RefCell::new(Vec::new());
    let answer = to_process_with(
        number,
        signal,
        || *own,
        |about| {
            asked.borrow_mut().push(about);
            leads
        },
        |sent, how| {
            calls.borrow_mut().push((sent, how));
            outcome
        },
    );
    (answer, calls.into_inner(), asked.into_inner())
}

/// What the door answered for `number`, when it should have refused it for `reason` with this
/// sentence and sent nothing. The helpers below return what they found and assert nothing: each
/// case asserts the answer in its own body.
fn refusal_found(
    what: &str,
    answered: (Answer, Calls),
    wanted: (Target, i32, Reason, String),
) -> Result<(), String> {
    let (answer, calls) = answered;
    let (target, number, reason, sentence) = wanted;
    let Err(SignalError::Refused(refused)) = &answer else {
        return Err(format!("{what} {number} was not refused: {answer:?}"));
    };
    if (refused.target(), refused.number(), refused.reason()) != (target, i64::from(number), reason)
    {
        return Err(format!(
            "{what} {number} was refused as {refused:?}, not as {reason:?}"
        ));
    }
    if refused.to_string() != sentence {
        return Err(format!("{what} {number} said {refused}, not {sentence}"));
    }
    if !calls.is_empty() {
        return Err(format!("{what} {number}: something was sent: {calls:?}"));
    }
    Ok(())
}

/// What the door answered for `number`, when it should have passed it and called the send once with
/// that number and the signal.
fn pass_found(what: &str, number: i32, answered: (Answer, Calls)) -> Result<(), String> {
    let (answer, calls) = answered;
    if answer != Ok(Sent::Delivered) {
        return Err(format!("{what} {number} was not delivered: {answer:?}"));
    }
    if calls != [(number, Signal::URG)] {
        return Err(format!("{what} {number}: the send was called as {calls:?}"));
    }
    Ok(())
}

/// The group `number` is refused for `reason`, with this sentence, and nothing is sent.
fn group_refused(own: &Own, number: i32, reason: Reason, tail: &str) -> Result<(), String> {
    refusal_found(
        "group",
        group_with(own, number, Signal::URG, Ok(())),
        (
            Target::Group,
            number,
            reason,
            format!("refused to signal process group {number}: {tail}"),
        ),
    )
}

/// The process `number` is refused for `reason`, with this sentence, and nothing is sent.
fn process_refused(own: &Own, number: i32, reason: Reason, tail: &str) -> Result<(), String> {
    refusal_found(
        "process",
        process_with(own, number, Signal::URG, Ok(())),
        (
            Target::Process,
            number,
            reason,
            format!("refused to signal process {number}: {tail}"),
        ),
    )
}

/// The group `number` passes, and the send is called once with that number and the signal.
fn group_passes(own: &Own, number: i32) -> Result<(), String> {
    pass_found(
        "group",
        number,
        group_with(own, number, Signal::URG, Ok(())),
    )
}

/// The process `number` passes, and the send is called once with that number and the signal.
fn process_passes(own: &Own, number: i32) -> Result<(), String> {
    pass_found(
        "process",
        number,
        process_with(own, number, Signal::URG, Ok(())),
    )
}

#[test]
fn d1_a_group_of_one_or_less_is_refused_first() {
    text_guard();
    for number in [1, 0, -1, -5, i32::MIN] {
        assert_eq!(
            group_refused(&own(), number, Reason::TooLow, TOO_LOW),
            Ok(())
        );
    }
    // The first refusal decides: a number of 1 or less is refused for it even when the caller's
    // own numbers could not be read.
    let unreadable = Own::injected(40, -1, -1, Some((17, -1, 17)));
    assert_eq!(
        group_refused(&unreadable, 1, Reason::TooLow, TOO_LOW),
        Ok(())
    );
}

#[test]
fn d2_a_process_of_one_or_less_is_refused_first() {
    text_guard();
    for number in [1, 0, -1, -5, i32::MIN] {
        assert_eq!(
            process_refused(&own(), number, Reason::TooLow, TOO_LOW),
            Ok(())
        );
    }
    let unreadable = Own::injected(40, -1, -1, Some((17, -1, 17)));
    assert_eq!(
        process_refused(&unreadable, 1, Reason::TooLow, TOO_LOW),
        Ok(())
    );
}

#[test]
fn d3_to_d6_a_group_is_refused_for_the_number_it_shares_with_this_process() {
    text_guard();
    assert_eq!(
        group_refused(&own(), 41, Reason::OwnGroup, OWN_GROUP),
        Ok(())
    );
    assert_eq!(
        group_refused(&own(), 42, Reason::OwnSession, SESSION_NUMBER),
        Ok(())
    );
    assert_eq!(
        group_refused(&own(), 17, Reason::Parent, PARENT_NUMBER),
        Ok(())
    );
    assert_eq!(
        group_refused(&own(), 18, Reason::ParentGroup, PARENT_GROUP),
        Ok(())
    );
}

#[test]
fn d7_a_group_is_refused_by_the_first_check_that_applies() {
    text_guard();
    // The group and the session of this process are one number: it is the group.
    assert_eq!(
        group_refused(
            &Own::injected(40, 41, 41, Some((17, 18, 17))),
            41,
            Reason::OwnGroup,
            OWN_GROUP,
        ),
        Ok(())
    );
    // The parent's number is this process's session: it is the session.
    assert_eq!(
        group_refused(
            &Own::injected(40, 41, 42, Some((42, 18, 42))),
            42,
            Reason::OwnSession,
            SESSION_NUMBER,
        ),
        Ok(())
    );
}

#[test]
fn d8_a_group_is_refused_when_a_number_to_compare_with_could_not_be_read() {
    text_guard();
    assert_eq!(
        group_refused(
            &Own::injected(40, -1, 42, Some((17, 18, 17))),
            4001,
            Reason::OwnGroupUnreadable,
            OWN_GROUP_UNREADABLE,
        ),
        Ok(())
    );
    assert_eq!(
        group_refused(
            &Own::injected(40, 41, -1, Some((17, 18, 17))),
            4001,
            Reason::OwnSessionUnreadable,
            OWN_SESSION_UNREADABLE,
        ),
        Ok(())
    );
    assert_eq!(
        group_refused(
            &Own::injected(40, 41, 42, Some((17, -1, 17))),
            4001,
            Reason::ParentGroupUnreadable,
            PARENT_GROUP_UNREADABLE,
        ),
        Ok(())
    );
    // An earlier check decides first: the group is this process's own though the parent's group
    // could not be read.
    assert_eq!(
        group_refused(
            &Own::injected(40, 41, 42, Some((17, -1, 17))),
            41,
            Reason::OwnGroup,
            OWN_GROUP,
        ),
        Ok(())
    );
}

#[test]
fn d9_a_group_outside_this_namespace_equals_no_number() {
    text_guard();
    assert_eq!(
        group_passes(&Own::injected(40, 0, 42, Some((17, 18, 17))), 4001),
        Ok(())
    );
    assert_eq!(
        group_passes(&Own::injected(40, 41, 0, Some((17, 18, 17))), 4001),
        Ok(())
    );
    assert_eq!(
        group_passes(&Own::injected(40, 41, 42, Some((17, 0, 17))), 4001),
        Ok(())
    );
}

#[test]
fn d10_a_parent_outside_this_namespace_adds_no_check() {
    text_guard();
    assert_eq!(group_passes(&Own::injected(40, 41, 42, None), 4001), Ok(()));
}

#[test]
fn d11_a_parent_that_is_process_one_has_no_exception() {
    text_guard();
    assert_eq!(
        group_refused(
            &Own::injected(40, 41, 42, Some((1, -1, 1))),
            4001,
            Reason::ParentGroupUnreadable,
            PARENT_GROUP_UNREADABLE,
        ),
        Ok(())
    );
    assert_eq!(
        group_passes(&Own::injected(40, 41, 42, Some((1, 1, 1))), 4001),
        Ok(())
    );
    assert_eq!(
        group_passes(&Own::injected(40, 41, 42, Some((1, 0, 1))), 4001),
        Ok(())
    );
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
    assert_eq!(process_refused(&own(), 40, Reason::ItSelf, IT_SELF), Ok(()));
    assert_eq!(
        process_refused(&own(), 42, Reason::SessionLeader, SESSION_NUMBER),
        Ok(())
    );
    assert_eq!(
        process_refused(&own(), 17, Reason::Parent, PARENT_PROCESS),
        Ok(())
    );
    assert_eq!(
        process_refused(&own(), 41, Reason::OwnGroupLeader, GROUP_NUMBER),
        Ok(())
    );
    assert_eq!(
        process_refused(&own(), 18, Reason::ParentGroupLeader, PARENT_GROUP_NUMBER),
        Ok(())
    );
    assert_eq!(process_refused(&own(), 1, Reason::TooLow, TOO_LOW), Ok(()));
    assert_eq!(
        process_refused(
            &Own::injected(40, 41, -1, Some((17, 18, 17))),
            4001,
            Reason::OwnSessionUnreadable,
            OWN_SESSION_UNREADABLE,
        ),
        Ok(())
    );
    assert_eq!(
        process_refused(
            &Own::injected(40, -1, 42, Some((17, 18, 17))),
            4001,
            Reason::OwnGroupUnreadable,
            OWN_GROUP_UNREADABLE,
        ),
        Ok(())
    );
    assert_eq!(
        process_refused(
            &Own::injected(40, 41, 42, Some((17, -1, 17))),
            4001,
            Reason::ParentGroupUnreadable,
            PARENT_GROUP_UNREADABLE,
        ),
        Ok(())
    );
}

#[test]
fn d16_a_process_is_refused_by_the_first_check_that_applies() {
    text_guard();
    // This process is its own session: it is itself, before it is the session.
    assert_eq!(
        process_refused(
            &Own::injected(40, 41, 40, Some((17, 18, 17))),
            40,
            Reason::ItSelf,
            IT_SELF,
        ),
        Ok(())
    );
    // The parent's number is the session's: it is the session.
    assert_eq!(
        process_refused(
            &Own::injected(40, 41, 42, Some((42, 18, 42))),
            42,
            Reason::SessionLeader,
            SESSION_NUMBER,
        ),
        Ok(())
    );
    // The own group could not be read: the number is still the session's.
    assert_eq!(
        process_refused(
            &Own::injected(40, -1, 42, Some((17, 18, 17))),
            42,
            Reason::SessionLeader,
            SESSION_NUMBER,
        ),
        Ok(())
    );
}

#[test]
fn d17_a_process_in_a_group_outside_this_namespace_equals_no_number() {
    text_guard();
    assert_eq!(
        process_passes(&Own::injected(40, 0, 42, Some((17, 18, 17))), 4001),
        Ok(())
    );
    assert_eq!(
        process_passes(&Own::injected(40, 41, 0, Some((17, 18, 17))), 4001),
        Ok(())
    );
    assert_eq!(
        process_passes(&Own::injected(40, 41, 42, Some((17, 0, 17))), 4001),
        Ok(())
    );
}

#[test]
fn d18_a_process_checks_a_parent_as_a_group_does() {
    text_guard();
    assert_eq!(
        process_passes(&Own::injected(40, 41, 42, None), 4001),
        Ok(())
    );
    assert_eq!(
        process_refused(
            &Own::injected(40, 41, 42, Some((1, -1, 1))),
            4001,
            Reason::ParentGroupUnreadable,
            PARENT_GROUP_UNREADABLE,
        ),
        Ok(())
    );
    assert_eq!(
        process_passes(&Own::injected(40, 41, 42, Some((17, 18, 17))), 4001),
        Ok(())
    );
    assert_eq!(
        process_passes(&Own::injected(40, 41, 42, Some((1, 1, 1))), 4001),
        Ok(())
    );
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
        assert_eq!(group_refused(&caller, 0, Reason::TooLow, TOO_LOW), Ok(()));
        assert_eq!(process_refused(&caller, 0, Reason::TooLow, TOO_LOW), Ok(()));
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
            assert_eq!(
                group_refused(&caller, number, Reason::TooLow, TOO_LOW),
                Ok(())
            );
            assert_eq!(
                process_refused(&caller, number, Reason::TooLow, TOO_LOW),
                Ok(())
            );
        }
    }
}

/// The largest number the door can be given is `i32::MAX`, and it passes: the send is called once
/// with that number. An unsigned 32-bit number above `i32::MAX` that a caller turned into a signed
/// one with a cast is negative, and both doors refuse it as too low; a wider number can become any
/// number under a cast, a valid target too. A caller converts with `i32::try_from` instead, and
/// does not call the door for a number that has no form.
#[test]
fn d25_the_largest_number_the_door_takes_passes_and_the_cast_of_a_larger_one_is_refused() {
    text_guard();
    assert_eq!(group_passes(&own(), i32::MAX), Ok(()));
    assert_eq!(process_passes(&own(), i32::MAX), Ok(()));
    for held in [i32::MAX.cast_unsigned() + 1, u32::MAX] {
        let cast = held.cast_signed();
        assert_eq!(group_refused(&own(), cast, Reason::TooLow, TOO_LOW), Ok(()));
        assert_eq!(
            process_refused(&own(), cast, Reason::TooLow, TOO_LOW),
            Ok(())
        );
    }
}

/// The question about the thread group is the last check of the process door. A number that every
/// other check passes is refused when the system says it names a thread that leads nothing, and
/// when the answer could not be read; it is sent when the number leads its group, and the send
/// then says whether the process is gone. A number that names nothing is not sent to (d32).
#[test]
fn d26_a_process_number_that_leads_no_thread_group_is_refused_last() {
    text_guard();
    for (leads, reason, tail) in [
        (Leads::Thread, Reason::NotGroupLeader, NOT_GROUP_LEADER),
        (
            Leads::Unreadable,
            Reason::GroupLeaderUnreadable,
            GROUP_LEADER_UNREADABLE,
        ),
    ] {
        let (answer, calls, asked) = process_leads(&own(), 4001, Signal::URG, Ok(()), leads);
        let Err(SignalError::Refused(refused)) = &answer else {
            panic!("{leads:?} was not refused: {answer:?}");
        };
        assert_eq!(refused.target(), Target::Process);
        assert_eq!(refused.number(), 4001);
        assert_eq!(refused.reason(), reason, "{leads:?}");
        assert_eq!(
            refused.to_string(),
            format!("refused to signal process 4001: {tail}")
        );
        assert!(calls.is_empty(), "nothing was sent: {calls:?}");
        assert_eq!(asked, [4001], "the system was asked about the number");
    }
    let (answer, calls, asked) = process_leads(&own(), 4001, Signal::URG, Ok(()), Leads::Leader);
    assert_eq!(answer, Ok(Sent::Delivered));
    assert_eq!(calls, [(4001, Signal::URG)]);
    assert_eq!(asked, [4001]);
    let (answer, calls, _) =
        process_leads(&own(), 4001, Signal::URG, Err(Errno::SRCH), Leads::Leader);
    assert_eq!(answer, Ok(Sent::Gone));
    assert_eq!(calls, [(4001, Signal::URG)]);
}

/// A process number that the system finds in use by no process and no thread is answered as gone,
/// and the send is not called: a send to it could reach whatever takes the number before the
/// send. The answer does not depend on what the send would have said, and the system is asked once.
#[test]
fn d32_a_process_number_that_nothing_holds_is_gone_and_nothing_is_sent() {
    text_guard();
    for outcome in [Ok(()), Err(Errno::SRCH), Err(Errno::PERM)] {
        let (answer, calls, asked) =
            process_leads(&own(), 4001, Signal::URG, outcome, Leads::NotInUse);
        assert!(calls.is_empty(), "the recorder holds the send: {calls:?}");
        assert_eq!(answer, Ok(Sent::Gone), "{outcome:?}");
        assert_eq!(asked, [4001], "{outcome:?}: the system was asked once");
    }
}

/// Every other check decides before the question, and none of them asks it: the number is refused
/// for the earlier reason whatever the system would say, and the system is not asked.
#[test]
fn d27_the_question_about_the_thread_group_is_asked_only_when_no_other_check_refused() {
    text_guard();
    let caller = own();
    for (number, reason) in [
        (1, Reason::TooLow),
        (40, Reason::ItSelf),
        (42, Reason::SessionLeader),
        (17, Reason::Parent),
        (41, Reason::OwnGroupLeader),
        (18, Reason::ParentGroupLeader),
    ] {
        let (answer, calls, asked) =
            process_leads(&caller, number, Signal::URG, Ok(()), Leads::Thread);
        let Err(SignalError::Refused(refused)) = &answer else {
            panic!("process {number} was not refused: {answer:?}");
        };
        assert_eq!(refused.reason(), reason, "process {number}");
        assert!(calls.is_empty(), "nothing was sent: {calls:?}");
        assert!(asked.is_empty(), "process {number}: the system was asked");
    }
    for (caller, reason) in [
        (
            Own::injected(40, 41, -1, Some((17, 18, 17))),
            Reason::OwnSessionUnreadable,
        ),
        (
            Own::injected(40, -1, 42, Some((17, 18, 17))),
            Reason::OwnGroupUnreadable,
        ),
        (
            Own::injected(40, 41, 42, Some((17, -1, 17))),
            Reason::ParentGroupUnreadable,
        ),
    ] {
        let (answer, calls, asked) =
            process_leads(&caller, 4001, Signal::URG, Ok(()), Leads::Thread);
        let Err(SignalError::Refused(refused)) = &answer else {
            panic!("{reason:?} was not decided first: {answer:?}");
        };
        assert_eq!(refused.reason(), reason);
        assert!(calls.is_empty() && asked.is_empty(), "{reason:?}");
    }
}

/// A number of 1 or less is refused before the caller's own numbers are asked for, by the group
/// door and the process door, and the system is not asked about it. A number above 1 asks for them
/// once.
#[test]
fn d28_a_number_of_one_or_less_is_refused_before_anything_is_read() {
    text_guard();
    let reads = Cell::new(0_u32);
    let asked = Cell::new(0_u32);
    let read = || {
        reads.set(reads.get() + 1);
        own()
    };
    for number in [i32::MIN, -41, -1, 0, 1] {
        let group = to_group_with(number, Signal::URG, read, |_, _| Ok(()));
        let process = to_process_with(
            number,
            Signal::URG,
            read,
            |_| {
                asked.set(asked.get() + 1);
                Leads::Leader
            },
            |_, _| Ok(()),
        );
        for answer in [group, process] {
            let Err(SignalError::Refused(refused)) = &answer else {
                panic!("{number} was not refused: {answer:?}");
            };
            assert_eq!(refused.reason(), Reason::TooLow, "{number}");
        }
    }
    assert_eq!(reads.get(), 0, "no read before a refusal of a low number");
    assert_eq!(
        asked.get(),
        0,
        "no question before a refusal of a low number"
    );
    let answer = to_group_with(4001, Signal::URG, read, |_, _| Ok(()));
    assert_eq!(answer, Ok(Sent::Delivered));
    assert_eq!(reads.get(), 1, "a number above 1 reads the numbers once");
}

/// A thread of this process, on Linux and Android: its number is accepted by a send and reaches
/// the whole process, and the live door refuses it, as a thread that leads nothing, with the
/// recorder empty.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn d29_the_number_of_a_thread_of_this_process_is_refused_by_the_live_form() {
    text_guard();
    let (told, heard) = std::sync::mpsc::channel();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        told.send(rustix::thread::gettid().as_raw_pid())
            .expect("this case listens");
        // The thread lives until the case has asked and drops the sender.
        let _ = held.recv();
    });
    let number = heard.recv().expect("the thread says its number");
    assert_ne!(
        u32::try_from(number).expect("a thread number is above 0"),
        std::process::id(),
        "a thread that leads nothing has a number of its own"
    );
    let calls = RefCell::new(Vec::<(i32, Signal)>::new());
    let answer = to_process_live(number, Signal::URG, |sent, how| {
        calls.borrow_mut().push((sent, how));
        Ok(())
    });
    drop(release);
    thread.join().expect("the thread ends");
    let Err(SignalError::Refused(refused)) = &answer else {
        panic!("a thread of this process was not refused: {answer:?}");
    };
    assert_eq!(refused.reason(), Reason::NotGroupLeader);
    assert_eq!(
        refused.to_string(),
        format!("refused to signal process {number}: {NOT_GROUP_LEADER}")
    );
    assert!(calls.borrow().is_empty(), "nothing was sent");
}

#[cfg(any(target_os = "linux", target_os = "android"))]
const D30_CHILD: &str = "d30_the_child_with_a_thread_of_its_own";
#[cfg(any(target_os = "linux", target_os = "android"))]
const D30_MARK: &str = "d30-child";

/// A child program of the case that d30 starts, kept with its own handle: when the case ends, the
/// guard closes the child's standard input, which is what the child waits for, and collects it. No
/// number of the child is ever signalled.
#[cfg(any(target_os = "linux", target_os = "android"))]
struct Waited(Child);

#[cfg(any(target_os = "linux", target_os = "android"))]
impl Drop for Waited {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

/// The child of d30: it starts a thread, says its own number and the thread's, and waits for its
/// standard input to end. Run alone, it waits on the input that the run gives it, so an ordinary
/// run does not reach it.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
#[ignore = "runs only as the child that d30 starts, by its exact name"]
fn d30_the_child_with_a_thread_of_its_own() {
    text_guard();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        println!(
            "{D30_MARK} {} {}",
            std::process::id(),
            rustix::thread::gettid().as_raw_pid()
        );
        let _ = held.recv();
    });
    let mut line = String::new();
    while std::io::stdin()
        .read_line(&mut line)
        .expect("standard input is read")
        > 0
    {
        line.clear();
    }
    drop(release);
    thread.join().expect("the thread ends");
}

/// How long d30 waits for the child to say its numbers, and how many lines it reads before it
/// stops looking for them.
#[cfg(any(target_os = "linux", target_os = "android"))]
const D30_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
#[cfg(any(target_os = "linux", target_os = "android"))]
const D30_LINES: usize = 200;

/// What the child said from its mark on, in the first line of its output that holds the mark. The
/// mark need not stand at the start of the line: a child that runs one test at a time has the
/// test harness print the test's name first, and the mark follows on the same line. The output
/// is read by a thread of its own, so that the wait is bounded; when the wait or the number of
/// lines runs out, or the output ends without the mark, the answer is what was read.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn said_by(output: std::process::ChildStdout) -> Result<String, String> {
    let (lines, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + D30_WAIT;
    let mut read = Vec::new();
    while read.len() < D30_LINES {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let Ok(line) = heard.recv_timeout(left) else {
            break;
        };
        if let Some(at) = line.find(D30_MARK) {
            return Ok(line[at..].to_owned());
        }
        read.push(line);
    }
    Err(format!(
        "the child did not say its numbers within {D30_WAIT:?} or {D30_LINES} lines; it said {read:?}"
    ))
}

/// A thread of another process, on Linux and Android: the case starts this program again as a
/// child that has a thread of its own, takes the thread's number from what the child says, and the
/// live door refuses it with the recorder empty. The child's own number is never given to the
/// door, and the child is collected through its handle.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn d30_the_number_of_a_thread_of_another_process_is_refused_by_the_live_form() {
    text_guard();
    let mut child = Waited(
        Command::new(std::env::current_exe().expect("this program"))
            .args(["--ignored", "--exact", D30_CHILD, "--nocapture"])
            .env_remove("RUST_TEST_NOCAPTURE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("runs this program again"),
    );
    let output = child.0.stdout.take().expect("the output is piped");
    let said = said_by(output).unwrap_or_else(|read| panic!("{read}"));
    let numbers: Vec<i32> = said
        .split_whitespace()
        .skip(1)
        .map(|word| word.parse().expect("a number"))
        .collect();
    let [process, thread] = numbers[..] else {
        panic!("the child's line holds two numbers: {said}");
    };
    assert_ne!(
        process, thread,
        "a thread that leads nothing has a number of its own"
    );
    let calls = RefCell::new(Vec::<(i32, Signal)>::new());
    let answer = to_process_live(thread, Signal::URG, |sent, how| {
        calls.borrow_mut().push((sent, how));
        Ok(())
    });
    let Err(SignalError::Refused(refused)) = &answer else {
        panic!("a thread of another process was not refused: {answer:?}");
    };
    assert_eq!(refused.reason(), Reason::NotGroupLeader);
    assert_eq!(
        refused.to_string(),
        format!("refused to signal process {thread}: {NOT_GROUP_LEADER}")
    );
    assert!(calls.borrow().is_empty(), "nothing was sent");
}

/// A sample text and the word the check names when it refuses it.
fn sample(text: &str, word: &str) -> (String, String) {
    (text.to_owned(), word.to_owned())
}

/// What the check refuses in `text`, given as the text of this program beside empty texts for the
/// three files it includes.
fn refused_in(text: &str) -> Vec<String> {
    let files = signal_text::RECORDER_FILES;
    signal_text::refused_words(&[
        (files[0], text),
        (files[1], ""),
        (files[2], ""),
        (files[3], ""),
    ])
}

/// The words of each list that the check refuses, as this program holds them. The check's own lists
/// are compared with these, so that a word taken out of a list, or put in without a sample, fails
/// the case that follows.
const SEND_LIST: [&str; 29] = [
    "kill_process_group",
    "kill_current_process_group",
    "kill_process",
    "killpg",
    "sigqueue",
    "tgkill",
    "pidfd_send_signal",
    "raise",
    "pthread_kill",
    "stop_process",
    "pthread_sigqueue",
    "thr_kill",
    "thr_kill2",
    "pdkill",
    "reaper_kill",
    "kill_team",
    "kill_thread",
    "send_signal",
    "taskKill",
    "_sigqueue",
    "SignalKill",
    "SignalKill_r",
    "SignalKillSigval",
    "SignalKillSigval_r",
    "start_kill",
    "kill_on_drop",
    "__syscall_SYS_kill",
    "__syscall_SYS_tkill",
    "TIOCSIG",
];
const SYS_LIST: [&str; 6] = [
    "SYS_kill",
    "SYS_tkill",
    "SYS_tgkill",
    "SYS_rt_sigqueueinfo",
    "SYS_rt_tgsigqueueinfo",
    "SYS_pidfd_send_signal",
];
const READ_LIST: [&str; 4] = ["getpgid", "getsid", "getpgrp", "tcgetsid"];
const FORM_LIST: [&str; 3] = ["extern", "asm", "global_asm"];
const START_UP_LIST: [&str; 4] = ["link_section", "ctor", "dtor", "used"];
const ALLOWED_LIST: [&str; 8] = [
    "test", "ignore", "cfg", "allow", "expect", "derive", "path", "doc",
];
const SEPARATOR_LIST: &str = ";&|()'\"`";

/// Each form the text check refuses is shown on a sample text that holds it, and a sample that
/// holds none is passed, so that a check that refused nothing, or everything, fails here. Every
/// word that names a send, a read, a form or a start-up attribute, each separator and each allowed
/// attribute has a sample of its own. Every word that names a command or an escape is made from
/// parts in this program, so that its own text passes the check it tests. The forms the check does
/// not see are named in the check's header and have no sample.
#[test]
fn d31_each_form_the_text_check_refuses_is_shown_on_a_sample() {
    text_guard();
    assert_eq!(signal_text::SEND_WORDS, SEND_LIST);
    assert_eq!(signal_text::SYS_WORDS, SYS_LIST);
    assert_eq!(signal_text::READ_WORDS, READ_LIST);
    assert_eq!(signal_text::FORM_WORDS, FORM_LIST);
    assert_eq!(signal_text::START_UP_ATTRIBUTES, START_UP_LIST);
    assert_eq!(signal_text::ALLOWED_ATTRIBUTES, ALLOWED_LIST);
    assert_eq!(signal_text::LITERAL_SEPARATORS, SEPARATOR_LIST);
    let plain = ["k", "ill"].concat();
    let hex = ["\\", "x41"].concat();
    let unicode = ["\\", "u{41}"].concat();
    let hex_i = ["\\", "x69"].concat();
    let unicode_i = ["\\", "u{69}"].concat();
    // The letter that the compiler reads as a plain `K` in a name: the Kelvin sign.
    let kelvin = '\u{212A}';
    let commands: Vec<String> = [
        ["k", "ill"],
        ["pk", "ill"],
        ["k", "illall"],
        ["sk", "ill"],
        ["tk", "ill"],
        ["taskk", "ill"],
    ]
    .iter()
    .map(|parts| parts.concat())
    .collect();
    let mut red = Vec::new();
    for word in SEND_LIST
        .iter()
        .chain(&SYS_LIST)
        .chain(&READ_LIST)
        .chain(&FORM_LIST)
        .chain(&["to_group", "to_process"])
    {
        red.push(sample(&format!("fn a() {{ {word}(1); }}"), word));
    }
    for attribute in START_UP_LIST {
        red.push(sample(
            &format!("#[{attribute}] fn a() {{}}"),
            &format!("a start-up attribute: {attribute}"),
        ));
    }
    for command in &commands {
        red.push(sample(
            &format!("fn a() {{ let s = \"sh -c {command} 1\"; }}"),
            &format!("a command word in a string: {command}"),
        ));
    }
    for command in commands.iter().filter(|command| **command != plain) {
        red.push(sample(
            &format!("fn a() {{ {command}(1, 2); }}"),
            &format!("a command word as a name: {command}"),
        ));
    }
    let in_a_string = format!("a command word in a string: {plain}");
    for separator in SEPARATOR_LIST.chars() {
        let escaped = if separator == '"' { "\\\"" } else { "" };
        let separator = if separator == '"' {
            String::new()
        } else {
            separator.to_string()
        };
        red.push(sample(
            &format!("fn a() {{ let s = \"x{escaped}{separator}{plain}\"; }}"),
            &in_a_string,
        ));
    }
    red.extend([
        sample(&format!("fn a() {{ libc::{plain}(1, 9); }}"), &plain),
        sample(&format!("fn a() {{ libc::r#{plain}(4001, 9); }}"), &plain),
        sample("fn a() { r#tgkill(1, 2, 3); }", "tgkill"),
        sample(&format!("fn a() {{ signal::{plain}(1, 9); }}"), &plain),
        sample(
            &format!("fn a(child: Child) {{ child.{plain}(); }}"),
            &plain,
        ),
        sample(
            &format!("fn a(child: Child) {{ child.{plain}::<>(); }}"),
            &plain,
        ),
        sample(&format!("fn {plain}() {{}}"), &plain),
        sample("fn a() { self.raise(1); }", "raise"),
        sample("fn a() { let s = concat!(\"a\", \"b\"); }", "concat!"),
        sample("use libc::{self as c};", "use with as"),
        sample("use libc as c;", "use with as"),
        sample("use {libc as c};", "use with as"),
        sample("use ::{libc as c};", "use with as"),
        sample("use std::io::Write as Other;", "use with as"),
        sample("use libc::*;", "use with *"),
        sample("use std::*;", "use with *"),
        sample(&format!("use ::libc::{{{plain}}};"), &plain),
        sample(&format!("use libc::r#{plain};"), &plain),
        sample(&format!("use nix::sys::signal::{{{plain}}};"), &plain),
        sample(
            &format!("use libc as c; fn a() {{ c::{plain}(1, 9); }}"),
            &plain,
        ),
        sample("fn a() { syscall(1, 2); }", "syscall"),
        sample("fn a() { syscall(SYS_getpid, 0); }", "syscall"),
        sample("fn a() { syscall(SYS_SEND, 0); }", "syscall"),
        sample("fn a() { syscall(libc::SYS_getpid + 1, 0); }", "syscall"),
        sample("fn a() { syscall(libc::CLOCKS_PER_SEC, 0); }", "syscall"),
        sample(
            "fn a() { unsafe { (libc::r#syscall)(62 as libc::c_long, 1, 15); } }",
            "syscall",
        ),
        sample("fn a() { let f = libc::syscall; }", "syscall"),
        sample("use libc::syscall;", "syscall"),
        sample(
            &format!("fn a(child: &mut Child) {{ let _ = std::process::Child::{plain}(child); }}"),
            &plain,
        ),
        sample(
            &format!("fn a(child: &mut Child) {{ Child::r#{plain}(child); }}"),
            &plain,
        ),
        sample(
            &format!("fn a(all: Vec<Child>) {{ all.into_iter().for_each(Child::{plain}); }}"),
            &plain,
        ),
        sample(
            "fn a() { libc::pthread_sigqueue(1, 15, value); }",
            "pthread_sigqueue",
        ),
        sample("fn a() { signal::send::x(); }", "signal"),
        sample("fn a() { super::send::x(); }", "super"),
        sample(
            &format!("fn a() {{ let s = \"'{plain}' -9 -1\"; }}"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ let s = \"/bin/{plain} 1\"; }}"),
            &in_a_string,
        ),
        // An escape, a line join and a raw identifier make the word they make; a byte string, a C
        // string and a raw string are read too.
        sample(
            &format!("fn a() {{ Command::new(\"k{hex_i}ll\"); }}"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ Command::new(\"k{unicode_i}ll\"); }}"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ Command::new(\"{}\\\n{}\"); }}", "ki", "ll"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ Command::new(\"{}\\\r\n  {}\"); }}", "ki", "ll"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ let s = b\"sh -c {plain} 1\"; }}"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ let s = c\"sh -c {plain} 1\"; }}"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ let s = r#\"x {plain} 1\"#; }}"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ let s = cr\"\\\"; libc::{plain}(-1, 9); let t = \"q\"; }}"),
            &plain,
        ),
        sample(
            &format!("#[expect(dead_code, reason = \"sh -c {plain} 1\")] fn a() {{}}"),
            &in_a_string,
        ),
        sample(
            &format!("fn a() {{ Signal{kelvin}ill(1); }}"),
            "a name that is not ASCII",
        ),
        sample(
            &format!("#[link_name = \"{}\"] static a: u8;", SEND_LIST[0]),
            &format!("a link name: {}", SEND_LIST[0]),
        ),
        sample(
            &format!("#[link_name = \"{plain}\"] static a: u8;"),
            &format!("a link name: {plain}"),
        ),
        // A module inside a module or a block names a file by a path that this check does not
        // follow.
        sample(
            "mod wrap { #[path = \"support/signal_text.rs\"] mod x; }",
            "an inline module: wrap",
        ),
        sample(
            "fn a() { #[path = \"support/signal_text.rs\"] mod x; }",
            "a module inside a block: x",
        ),
        // A text that cannot be read as the compiler reads it is refused, not skipped.
        sample("fn a() { let s = \"unended; }", "a text that does not lex"),
        sample(
            "fn a() { rustix::process::setsid(/*ERROR*/); }",
            "a literal of a kind this reading does not know",
        ),
        sample(
            "#!/x \"\n#[allow(unsafe_code)] fn a() { unsafe { x(); } }\n// \"\n",
            "a text that begins with a shebang line",
        ),
        sample(
            "\u{feff}#!/x \"\nfn a() {}\n// \"\n",
            "a text that begins with a shebang line",
        ),
        sample("---\nfn a() {}\n---\n", "a text that begins with a dash"),
        sample("vec![1];", "a macro outside every function: vec!"),
        sample("macro_rules! m { () => {} }", "macro_rules!"),
        sample(
            "#[cfg_attr(a, test)] fn a() {}",
            "an attribute the check does not know: cfg_attr",
        ),
        sample(
            "#[tokio::test] fn a() {}",
            "an attribute the check does not know: tokio::test",
        ),
        sample(
            "#[bench] fn a() {}",
            "an attribute the check does not know: bench",
        ),
        sample(
            "mod other;",
            "a file that is not in the list: tests/other.rs",
        ),
        sample(
            "fn a() { include!(\"other.rs\"); }",
            "a file that is not in the list: tests/other.rs",
        ),
        sample(
            "#[path = \"elsewhere.rs\"] mod x;",
            "a file that is not in the list: tests/elsewhere.rs",
        ),
        // A `path` attribute that stands on no module does not hide the plain module after it.
        sample(
            "#[path = \"support/signal_text.rs\"] fn f() {} mod other;",
            "a file that is not in the list: tests/other.rs",
        ),
    ]);
    for (text, wanted) in &red {
        let words = refused_in(text);
        assert!(
            words.contains(wanted),
            "`{text}` is refused as `{wanted}`, not as {words:?}"
        );
    }
    // A text that lexes and does not parse keeps every rule on its tokens and is refused as one
    // more thing; a form that the reading can not place is refused by what it says.
    let words = refused_in("fn a() { extern(1); }");
    assert!(words.contains(&"extern".to_owned()), "{words:?}");
    assert!(
        words
            .iter()
            .any(|word| word.starts_with(source_scan::NOT_PARSED)),
        "{words:?}"
    );
    for text in [
        "#[path = \"support/signal_text.rs\"] fn f() {} mod other;",
        "fn a() { m! { mod hidden; } }",
        "#[cfg_attr(unix, path = \"support/signal_text.rs\")] mod x;",
    ] {
        let words = refused_in(text);
        assert!(
            words
                .iter()
                .any(|word| word.starts_with(signal_text::NOT_PLACED)),
            "`{text}`: {words:?}"
        );
    }
    let mut green = vec![
        "fn a() -> u32 { 1 }".to_owned(),
        "use std::cell::Cell; use libc::c_long; fn a() { let _ = 1; }".to_owned(),
        "use std::io::Write as _;".to_owned(),
        "fn a() { syscall(libc::SYS_getpid, 0); }".to_owned(),
        "fn a() { libc::syscall(libc::SYS_getpid, 0); }".to_owned(),
        // Allowed on purpose (the check's header lists them): they signal only the caller.
        "fn a() { std::process::abort(); }".to_owned(),
        "fn a() { libc::alarm(1); libc::pthread_cancel(thread); }".to_owned(),
        "fn a() { libc::setitimer(libc::ITIMER_REAL, &value, std::ptr::null_mut()); }".to_owned(),
        "fn a() { let s = \"the 'owner' installs the plugin\"; }".to_owned(),
        format!("fn a() {{ let s = r\"{hex}\"; }}"),
        // An escape that makes no command word is read and passes.
        format!("fn a() {{ let s = \"{hex}\"; }}"),
        format!("fn a() {{ let s = \"{unicode}\"; }}"),
        // Documentation and comments hold words that are no code.
        format!("/// The word {plain} in a doc comment is no call.\nfn a() {{}}"),
        format!("//! The word {plain} in an inner doc comment.\nfn a() {{}}"),
        format!("/** The word {plain} in a block doc comment. */\nfn a() {{}}"),
        format!("// The word {plain} in a comment.\nfn a() {{}} /* {plain} */"),
        format!("#[doc = \"the word {plain}\"] fn a() {{}}"),
        "#![allow(dead_code)]\nfn a() {}".to_owned(),
        "\u{feff}#![allow(dead_code)]\nfn a() {}".to_owned(),
        "fn a() { let c = 'x'; let b = b'y'; let n = 0_i32; let l: &'static str = \"\"; }"
            .to_owned(),
        "fn a() { let s = r\"ab\\\ncd\"; }".to_owned(),
        "fn a() { let s = [\"a\", \"b\"].concat(); }".to_owned(),
    ];
    for attribute in ALLOWED_LIST {
        green.push(match attribute {
            "cfg" => "#[cfg(unix)] fn a() {}".to_owned(),
            "derive" => "#[derive(Debug)] struct A;".to_owned(),
            "allow" | "expect" => format!("#[{attribute}(dead_code)] fn a() {{}}"),
            "path" => "#[path = \"support/signal_text.rs\"] mod x;".to_owned(),
            "doc" => "#[doc = \"text\"] fn a() {}".to_owned(),
            other => format!("#[{other}] fn a() {{}}"),
        });
    }
    for text in &green {
        assert_eq!(refused_in(text), Vec::<String>::new(), "`{text}`");
    }
    // The rules about the files of the program.
    let files = signal_text::RECORDER_FILES;
    let outside = signal_text::refused_words(&[
        (files[0], ""),
        (files[1], ""),
        (files[2], ""),
        (files[3], ""),
        ("tests/other.rs", ""),
    ]);
    assert!(outside.contains(&"a text that is not in the list".to_owned()));
    let twice = signal_text::refused_words(&[
        (files[0], ""),
        (files[0], ""),
        (files[1], ""),
        (files[2], ""),
        (files[3], ""),
    ]);
    assert!(twice.contains(&"a text given twice".to_owned()));
    let missing = signal_text::refused_words(&[(files[0], ""), (files[1], ""), (files[2], "")]);
    assert!(missing.contains(&"a file of the list that the program did not give".to_owned()));
    let whole = signal_text::refused_words(&[
        (files[0], ""),
        (files[1], ""),
        (files[2], ""),
        (files[3], ""),
    ]);
    assert!(
        whole.is_empty(),
        "the four files, empty, hold nothing: {whole:?}"
    );
}

/// What a role that has every fact reads in a contained run: the first process is the containment
/// tool's, and the first process's group and session read 1.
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
        let line = format!("signal_door: stopped, a containment fact does not hold: {name}\n");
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
fn d22_a_program_for_which_a_fact_does_not_hold_stops_with_the_stop_line_and_exit_78() {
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
    // The first fact that fails here: not Linux, then a first process that is not the containment
    // tool's, then the identity file that the tool puts in a run, which an ordinary run lacks.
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
        format!("signal_door: stopped, a containment fact does not hold: {fact}\n")
    );
}
