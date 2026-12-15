//! Which command a report is about: the worker's serial for each command, and where the command
//! with a serial stands.
//!
//! The records are the module's own, taken the way a session takes the shell's reports, so the
//! cases need no shell and no session. Nothing here waits.

use kr_protocol::ids::{CommandWaitId, SessionId};
use kr_protocol::root::{CwdRevision, PromptGeneration, RootCommandBlockParams};
use kr_protocol::scalars::{DurationMs, Nullable, TimestampMs, U64, Uuid};
use kr_protocol::session_command_result::{CommandResultState, SessionCommandResultResult};
use kr_worker::command_records::{Admission, CommandRecords, CommandRecordsPrivacy};
use kr_worker::privacy::{PrivacyGeneration, PrivacySubsystem};

/// The start the shell reports for the line accepted at `generation`, at its own time `at`.
fn start(generation: u64, at: u64, command: &str) -> RootCommandBlockParams {
    RootCommandBlockParams {
        session_id: SessionId::new(Uuid::from_bytes([7; 16])),
        prompt_generation: PromptGeneration::new(generation),
        command: command.to_owned(),
        started_at_ms: TimestampMs::new(at),
        duration_ms: Nullable::null(),
        exit_status: Nullable::null(),
        cwd: "/work".to_owned(),
        cwd_revision: CwdRevision::new(1),
    }
}

/// The end the shell reports for the same command: the start again, with how long it ran and how
/// it ended.
fn end(started: &RootCommandBlockParams, ran_ms: u64, status: u64) -> RootCommandBlockParams {
    RootCommandBlockParams {
        duration_ms: Nullable::some(DurationMs::new(ran_ms)),
        exit_status: Nullable::some(U64::new(status)),
        ..started.clone()
    }
}

/// Takes `block` as a session does while it keeps records: the records decide once whether to keep
/// it, and then take it. No moment has been noted and the clock reads its largest value, so the
/// clock leaves nothing out.
fn feed(records: &mut CommandRecords, block: RootCommandBlockParams) -> Option<U64> {
    let admission = records.admit(&block, true, TimestampMs::new(u64::MAX));
    records.take(block, admission)
}

/// Takes `block` as a session does while it keeps no records.
fn feed_private(records: &mut CommandRecords, block: RootCommandBlockParams) -> Option<U64> {
    let admission = records.admit(&block, false, TimestampMs::new(u64::MAX));
    records.take(block, admission)
}

/// Takes `block` as a session does while it keeps records and its clock reads `now`: the records
/// decide once whether to keep it, by the moment they resumed and by `now`, and then take it.
fn feed_at(records: &mut CommandRecords, block: RootCommandBlockParams, now: u64) -> Option<U64> {
    let admission = records.admit(&block, true, TimestampMs::new(now));
    records.take(block, admission)
}

fn states(records: &CommandRecords, serial: u64) -> CommandResultState {
    records.standing(serial).state
}

fn only(state: CommandResultState) -> SessionCommandResultResult {
    SessionCommandResultResult::only(state)
}

#[test]
fn line_zero_can_start_the_first_command() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(0, 1_000, "make"));
    assert_eq!(records.running(), Some(1));
    assert!(!records.line_left_out());
}

#[test]
fn a_removal_keeps_the_boundary_for_an_older_start() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(7, 1_000, "make"));
    CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    feed(&mut records, start(6, 500, "older"));
    assert_eq!(records.running(), None);
    assert_eq!(records.next_serial(), 2);
}

#[test]
fn an_earlier_held_end_does_not_repeat_its_failure_notice() {
    let mut records = CommandRecords::default();
    let failed = end(&start(1, 1_000, "make"), 10, 7);
    assert_eq!(feed(&mut records, failed.clone()), Some(U64::new(7)));
    feed(&mut records, start(2, 2_000, "next"));
    assert_eq!(feed(&mut records, failed), None);
}

#[test]
fn a_stray_end_marks_the_line_for_a_later_end_that_is_left_out() {
    let mut records = CommandRecords::default();
    let running = start(1, 1_000, "make");
    feed(&mut records, running.clone());
    // Outside the shell's order, an end with another stamp marks the line but ends no command.
    let stray = end(&start(1, 1_500, "other"), 10, 7);
    assert_eq!(feed(&mut records, stray.clone()), Some(U64::new(7)));
    assert_eq!(feed(&mut records, stray), None);
    assert_eq!(feed_private(&mut records, end(&running, 10, 7)), None);
    assert_eq!(states(&records, 1), CommandResultState::Gone);
}

#[test]
fn a_left_out_start_after_an_end_keeps_the_notice_mark() {
    let mut records = CommandRecords::default();
    let command = start(1, 1_000, "make");
    let failed = end(&command, 10, 7);
    assert_eq!(
        feed_private(&mut records, failed.clone()),
        Some(U64::new(7))
    );
    // The shell never sends a start after its end.
    feed_private(&mut records, command);
    assert_eq!(feed_private(&mut records, failed), None);
}

#[test]
fn a_command_gets_its_serial_at_its_start_and_an_end_completes_that_command() {
    let mut records = CommandRecords::default();
    assert_eq!(records.next_serial(), 1);
    assert_eq!(states(&records, 1), CommandResultState::NoneYet);

    let first = start(4, 1_000, "make");
    assert_eq!(feed(&mut records, first.clone()), None);
    assert_eq!(records.running(), Some(1));
    assert_eq!(records.next_serial(), 2);
    assert_eq!(
        records.standing(1),
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    assert_eq!(
        feed(&mut records, end(&first, 4_200, 7)),
        Some(U64::new(7)),
        "a failure is the attention store's, once"
    );
    let ended = records.standing(1);
    assert_eq!(ended.state, CommandResultState::Ended);
    assert_eq!(
        ended.exit_status.as_ref().map(|status| status.get()),
        Some(7)
    );
    assert_eq!(
        ended.duration_ms.as_ref().map(|duration| duration.get()),
        Some(4_200)
    );
    assert_eq!(ended.started_at_ms.as_ref().map(|at| at.get()), Some(1_000));
    assert_eq!(
        ended.ended_at_ms.as_ref().map(|at| at.get()),
        Some(5_200),
        "the end is the start plus the duration"
    );
    assert_eq!(records.running(), None);
    assert_eq!(records.retained(), 1, "the end replaced the start");
}

#[test]
fn a_continuation_line_that_sends_its_start_again_keeps_one_serial() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(3, 1_000, "echo one \\"));
    // The line goes on: the shell sends the start of the same command again, with the stamp that
    // the first start took and the text joined.
    let again = start(3, 1_000, "echo one \\\n two");
    feed(&mut records, again.clone());

    assert_eq!(records.retained(), 1, "one command, one record");
    assert_eq!(records.next_serial(), 2, "no second serial was given");
    assert_eq!(records.running(), Some(1));
    assert_eq!(
        records.newest().map(|block| block.command.as_str()),
        Some("echo one \\\n two")
    );

    feed(&mut records, end(&again, 100, 0));
    assert_eq!(states(&records, 1), CommandResultState::Ended);
}

#[test]
fn an_end_with_no_start_is_kept_for_the_readers_and_is_never_an_end_for_a_waiter() {
    let mut records = CommandRecords::default();
    let stray = end(&start(9, 1_000, "false"), 5, 3);
    assert_eq!(
        feed(&mut records, stray.clone()),
        Some(U64::new(3)),
        "the failure still goes to the attention store"
    );
    assert_eq!(
        feed(&mut records, stray.clone()),
        None,
        "and goes there once"
    );
    assert_eq!(
        records.retained(),
        1,
        "the readers of the session still show it"
    );
    assert_eq!(records.newest(), Some(&stray));
    assert_eq!(records.next_serial(), 1, "no serial was taken");
    assert_eq!(
        states(&records, 1),
        CommandResultState::NoneYet,
        "a waiter on the idle baseline keeps waiting for the next start"
    );
    assert_eq!(records.running(), None);
    assert_eq!(
        states(&records, 0),
        CommandResultState::Gone,
        "the stray end has no serial, not even the one before the first"
    );

    // The command that starts next has the serial the waiter holds, and the stray one is no end.
    let next = start(10, 2_000, "true");
    feed(&mut records, next.clone());
    assert_eq!(states(&records, 1), CommandResultState::Running);
    feed(&mut records, end(&next, 5, 0));
    assert_eq!(states(&records, 1), CommandResultState::Ended);

    // A stray end that arrives while a command runs is no end of it and takes nothing of its place.
    // It is the end of a later line, though: the shell went on, so the command that ran is over and
    // no end of it will come.
    feed(&mut records, start(11, 3_000, "sleep"));
    assert_eq!(states(&records, 2), CommandResultState::Running);
    assert_eq!(records.running(), Some(2));
    let stray_again = end(&start(12, 4_000, "false"), 5, 1);
    assert_eq!(feed(&mut records, stray_again), Some(U64::new(1)));
    assert_eq!(
        states(&records, 2),
        CommandResultState::Gone,
        "the stray end is not the end of the command before it, which is over"
    );
    assert_eq!(records.running(), None);
    assert_eq!(
        records.next_serial(),
        3,
        "the stray end took no serial of its own"
    );

    // A second end for a line whose command ended already is outside the order that a shell
    // reports in: the command keeps its answer. An end with no start that follows is no end of
    // that command, whatever serial was given last.
    let mut records = CommandRecords::default();
    let ran = start(20, 1_000, "make");
    feed(&mut records, ran.clone());
    feed(&mut records, end(&ran, 5, 0));
    assert_eq!(states(&records, 1), CommandResultState::Ended);
    feed(&mut records, end(&ran, 9, 0));
    assert_eq!(
        states(&records, 1),
        CommandResultState::Ended,
        "a second end leaves the command that ended with its answer"
    );
    assert_eq!(
        feed(&mut records, end(&start(21, 2_000, "false"), 7, 3)),
        Some(U64::new(3))
    );
    assert_eq!(
        states(&records, 1),
        CommandResultState::Ended,
        "an end with no start is no end of the command whose serial was given last"
    );
    assert_eq!(records.next_serial(), 2, "and it took no serial of its own");
}

#[test]
fn a_command_the_shell_went_on_from_stays_gone_when_an_end_of_an_earlier_line_comes() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(5, 1_000, "sleep"));
    assert_eq!(states(&records, 1), CommandResultState::Running);

    // An end with no start, for a later line: the shell went on from the command that ran.
    assert_eq!(
        feed(&mut records, end(&start(6, 2_000, "false"), 5, 1)),
        Some(U64::new(1))
    );
    assert_eq!(states(&records, 1), CommandResultState::Gone);
    assert_eq!(records.running(), None);

    // The late end of an earlier line, whose record is not held, brings nothing back.
    assert_eq!(feed(&mut records, end(&start(4, 500, "true"), 5, 0)), None);
    assert_eq!(states(&records, 1), CommandResultState::Gone);
    assert_eq!(records.running(), None);
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2),
        "a wait that binds now waits for the command that starts next"
    );
}

#[test]
fn a_late_end_of_an_earlier_line_changes_nothing_for_the_command_that_runs() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(4, 2_000, "sleep"));
    assert_eq!(records.running(), Some(1));

    // The line counter only goes up, so an end of line 3 after a start of line 4 is outside the
    // order that a shell reports in.
    assert_eq!(
        feed(&mut records, end(&start(3, 1_000, "make"), 5, 0)),
        None
    );
    assert_eq!(
        records.line(),
        Some(PromptGeneration::new(4)),
        "a report of an earlier line does not move the slot of the newest line taken"
    );
    assert_eq!(states(&records, 1), CommandResultState::Running);
    assert_eq!(records.running(), Some(1));
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::Running, 1),
        "a wait that binds now is bound to the command that runs"
    );
}

#[test]
fn a_second_end_with_another_status_leaves_the_first_answer_standing() {
    let mut records = CommandRecords::default();
    let first = start(1, 1_000, "one");
    feed(&mut records, first.clone());
    let first_end = end(&first, 10, 0);
    feed(&mut records, first_end.clone());
    assert_eq!(states(&records, 1), CommandResultState::Ended);

    // Another ending of the same line, with another status and text: the shell reports one end
    // for each command, so this report is outside its order.
    let other = RootCommandBlockParams {
        command: "other".to_owned(),
        ..end(&first, 20, 5)
    };
    assert_eq!(
        feed(&mut records, other),
        None,
        "it is the repeat of an ending as far as the attention store can tell"
    );
    assert_eq!(
        records.newest(),
        Some(&first_end),
        "the readers still see the first end: the second keeps nothing"
    );
    let kept = records.standing(1);
    assert_eq!(kept.state, CommandResultState::Ended);
    assert_eq!(
        kept.exit_status.as_ref().map(|status| status.get()),
        Some(0),
        "a wait bound to the first command is answered with the first status"
    );
    assert_eq!(
        kept.duration_ms.as_ref().map(|duration| duration.get()),
        Some(10)
    );
}

#[test]
fn the_shells_clock_orders_no_commands() {
    let mut records = CommandRecords::default();
    let first = start(1, 5_000, "one");
    feed(&mut records, first.clone());
    feed(&mut records, end(&first, 10, 0));

    // The next command starts at an earlier time, and the one after it at the same time.
    let second = start(2, 4_000, "two");
    feed(&mut records, second.clone());
    assert_eq!(records.running(), Some(2), "a step back is a new command");
    feed(&mut records, end(&second, 10, 0));
    let third = start(3, 4_000, "three");
    feed(&mut records, third.clone());
    assert_eq!(
        records.running(),
        Some(3),
        "two starts with one time are two commands"
    );
    assert_eq!(states(&records, 1), CommandResultState::Ended);
    assert_eq!(states(&records, 2), CommandResultState::Ended);

    // An end for the command before, arriving late, is no end of the one that runs.
    assert_eq!(feed(&mut records, end(&second, 10, 0)), None);
    assert_eq!(records.running(), Some(3));
    assert_eq!(states(&records, 3), CommandResultState::Running);
}

#[test]
fn a_start_of_a_line_that_the_shell_went_past_takes_no_serial_and_leaves_its_command_ended() {
    let mut records = CommandRecords::default();
    let first = start(1, 1_000, "one");
    feed(&mut records, first.clone());
    feed(&mut records, end(&first, 10, 5));

    // A start of the same line arrives after its end, which a shell does not send, so this report
    // is outside its order. No command runs and the line is not above the newest line taken, so it
    // is of the third kind: it starts no command and takes no serial.
    feed(&mut records, start(1, 2_000, "again"));
    assert_eq!(
        records.running(),
        None,
        "a start of a line that was taken before starts no command"
    );
    assert_eq!(records.next_serial(), 2, "and it takes no serial");
    assert_eq!(states(&records, 1), CommandResultState::Ended);
    let kept = records.standing(1);
    assert_eq!(
        kept.exit_status.as_ref().map(|status| status.get()),
        Some(5),
        "the first command keeps its own status"
    );
}

#[test]
fn a_command_that_another_followed_before_it_ended_is_gone() {
    let mut records = CommandRecords::default();
    let first = start(1, 1_000, "one");
    feed(&mut records, first.clone());
    let second = start(2, 2_000, "two");
    feed(&mut records, second.clone());

    assert_eq!(records.standing(1), only(CommandResultState::Gone));
    assert_eq!(states(&records, 2), CommandResultState::Running);

    // Its end, arriving now, does not bring it back, and does not end the one that runs.
    assert_eq!(feed(&mut records, end(&first, 10, 0)), None);
    assert_eq!(records.standing(1), only(CommandResultState::Gone));
    assert_eq!(states(&records, 2), CommandResultState::Running);
    feed(&mut records, end(&second, 10, 0));
    assert_eq!(states(&records, 2), CommandResultState::Ended);
}

#[test]
fn a_serial_the_worker_does_not_hold_is_gone_and_only_the_next_is_not_yet() {
    let mut records = CommandRecords::default();
    // One more command than the records keep.
    for generation in 1..=65 {
        let block = start(generation, generation * 10, "run");
        feed(&mut records, block.clone());
        feed(&mut records, end(&block, 1, 0));
    }
    assert_eq!(records.retained(), 64);
    assert_eq!(
        records.standing(1),
        only(CommandResultState::Gone),
        "the oldest was dropped, and the next oldest is not given in its place"
    );
    assert_eq!(states(&records, 2), CommandResultState::Ended);
    assert_eq!(states(&records, 65), CommandResultState::Ended);
    assert_eq!(states(&records, 66), CommandResultState::NoneYet);
    assert_eq!(records.standing(67), only(CommandResultState::Gone));
    assert_eq!(records.standing(0), only(CommandResultState::Gone));
}

#[test]
fn a_start_and_a_duration_that_do_not_add_up_to_a_time_are_gone() {
    let mut records = CommandRecords::default();
    let first = start(1, u64::MAX - 1, "late");
    feed(&mut records, first.clone());
    feed(&mut records, end(&first, 5, 0));
    assert_eq!(records.standing(1), only(CommandResultState::Gone));
}

#[test]
fn a_command_that_is_not_kept_spends_a_serial_only_for_a_wait_bound_to_it() {
    // No wait is bound: nothing is spent, and the next command that is kept has the serial 1.
    let mut records = CommandRecords::default();
    let private = start(1, 1_000, "secret");
    feed_private(&mut records, private.clone());
    assert_eq!(records.retained(), 0);
    assert_eq!(
        records.next_serial(),
        1,
        "no wait holds the serial: none is spent"
    );
    assert!(records.withheld_runs(), "a command runs that is not kept");
    assert_eq!(states(&records, 1), CommandResultState::NoneYet);
    feed_private(&mut records, end(&private, 10, 0));
    assert!(!records.withheld_runs());
    feed(&mut records, start(2, 2_000, "kept"));
    assert_eq!(records.running(), Some(1));

    // A wait bound at rest to the serial 1 before the command: the command spends that serial, so
    // the wait reads gone and the next command that is kept never takes it.
    let mut records = CommandRecords::default();
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 1)
    );
    let private = start(1, 1_000, "secret");
    feed_private(&mut records, private.clone());
    assert_eq!(
        records.next_serial(),
        2,
        "the serial the wait holds is spent"
    );
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone)
    );
    feed_private(&mut records, end(&private, 10, 0));
    feed(&mut records, start(2, 2_000, "kept"));
    assert_eq!(records.running(), Some(2));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "the wait never reads the command that was kept after it"
    );
}

#[test]
fn a_left_out_start_of_a_line_taken_before_spends_the_serial_a_wait_holds() {
    let mut records = CommandRecords::default();
    // A line is left out and ends. A wait then binds at rest to the next serial.
    let first = start(3, 1_000, "one");
    feed_private(&mut records, first.clone());
    feed_private(&mut records, end(&first, 10, 0));
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 1)
    );
    // A start of the same line comes again, outside the order that the shell reports in, and is
    // left out.
    feed_private(&mut records, start(3, 2_000, "two"));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "the start spent the serial the wait held, though its line was marked left out already"
    );
    feed_private(&mut records, end(&start(3, 2_000, "two"), 10, 0));
    // The next command that is kept never has the serial the wait held.
    feed(&mut records, start(4, 3_000, "kept"));
    assert_eq!(records.running(), Some(2));
}

#[test]
fn privacy_mode_removes_the_records_and_every_serial_given_before_it_reads_gone() {
    let mut records = CommandRecords::default();
    let running = start(1, 1_000, "deploy");
    feed(&mut records, running.clone());
    let waiting_for = records.next_serial();
    assert_eq!(states(&records, 1), CommandResultState::Running);
    assert_eq!(states(&records, waiting_for), CommandResultState::NoneYet);

    let removed = CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    assert_eq!(removed.records, 1);
    assert_eq!(records.retained(), 0);
    assert_eq!(records.standing(1), only(CommandResultState::Gone));
    // No wait was bound to the serial the next command was to have: the removal spends nothing.
    assert_eq!(records.next_serial(), waiting_for);
    assert_eq!(states(&records, waiting_for), CommandResultState::NoneYet);

    // The command that ran when privacy mode turned on is not brought back by its end.
    assert_eq!(feed(&mut records, end(&running, 10, 0)), None);
    assert_eq!(records.retained(), 0);

    // A wait bound at rest to the next serial before a removal: the removal spends that serial.
    let mut records = CommandRecords::default();
    let first = start(1, 1_000, "one");
    feed(&mut records, first.clone());
    feed(&mut records, end(&first, 10, 0));
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );
    CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    assert_eq!(
        records.standing(2),
        only(CommandResultState::Gone),
        "the serial the wait held is spent"
    );
    assert_eq!(records.next_serial(), 3);
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone)
    );
}

#[test]
fn a_private_period_spends_at_most_one_serial_whatever_was_typed_in_it() {
    // A removal and ten commands left out, with no wait bound: the serials do not move.
    let mut records = CommandRecords::default();
    let first = start(1, 1_000, "one");
    feed(&mut records, first.clone());
    feed(&mut records, end(&first, 10, 0));
    let before = records.next_serial();
    CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    for line in 10..20 {
        let typed = start(line, 2_000 + line, "typed");
        feed_private(&mut records, typed.clone());
        feed_private(&mut records, end(&typed, 5, 0));
    }
    assert_eq!(
        records.next_serial(),
        before,
        "the count of the commands typed in the period is in no serial"
    );
    feed(&mut records, start(30, 5_000, "kept"));
    assert_eq!(records.running(), Some(before));

    // The same with a wait bound at rest before the period: one serial is spent for all of it.
    let mut records = CommandRecords::default();
    feed(&mut records, first.clone());
    feed(&mut records, end(&first, 10, 0));
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, before)
    );
    CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    for line in 10..20 {
        let typed = start(line, 2_000 + line, "typed");
        feed_private(&mut records, typed.clone());
        feed_private(&mut records, end(&typed, 5, 0));
    }
    assert_eq!(
        records.next_serial(),
        before + 1,
        "one serial is spent for the whole period"
    );
    assert_eq!(
        records.answer(wait(1), Some(before), true),
        only(CommandResultState::Gone)
    );
    feed(&mut records, start(30, 5_000, "kept"));
    assert_eq!(records.running(), Some(before + 1));
}

/// The identifier of the wait numbered `n`.
fn wait(n: u128) -> CommandWaitId {
    CommandWaitId::new(Uuid::from_bytes(n.to_be_bytes()))
}

fn serial_of(answer: &SessionCommandResultResult) -> Option<u64> {
    answer.serial.as_ref().map(|serial| serial.get())
}

#[test]
fn a_wait_bound_at_rest_is_bound_to_the_next_command_and_a_repeat_returns_that_binding() {
    let mut records = CommandRecords::default();
    let bound = records.answer(wait(1), None, true);
    assert_eq!(
        bound,
        SessionCommandResultResult::of(CommandResultState::NoneYet, 1)
    );

    // Two commands run before the first answer's repeat arrives.
    let first = start(1, 1_000, "one");
    feed(&mut records, first.clone());
    feed(&mut records, end(&first, 10, 0));
    feed(&mut records, start(2, 2_000, "two"));

    let repeated = records.answer(wait(1), None, true);
    assert_eq!(
        repeated.state,
        CommandResultState::Ended,
        "the repeat is told about the first command, not the one that runs now"
    );
    assert_eq!(serial_of(&repeated), Some(1));
    // Another wait binds to the command that runs.
    let other = records.answer(wait(2), None, true);
    assert_eq!(
        other,
        SessionCommandResultResult::of(CommandResultState::Running, 2)
    );
}

#[test]
fn a_bound_wait_is_answered_for_its_own_serial_and_never_for_another() {
    let mut records = CommandRecords::default();
    let first = start(1, 1_000, "one");
    feed(&mut records, first.clone());
    let bound = records.answer(wait(1), None, true);
    assert_eq!(
        bound,
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    feed(&mut records, end(&first, 10, 0));
    let second = start(2, 2_000, "two");
    feed(&mut records, second.clone());
    assert_eq!(
        records.answer(wait(1), Some(1), true).state,
        CommandResultState::Ended
    );
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone),
        "the worker does not answer for the command that follows"
    );
    assert_eq!(
        records.answer(wait(9), Some(2), true),
        SessionCommandResultResult::of(CommandResultState::Running, 2),
        "a wait the table does not hold is answered from the records, for the serial it names"
    );
}

#[test]
fn two_waiters_keep_the_first_result_after_the_next_command_ends() {
    let mut records = CommandRecords::default();
    let first = start(4, 1_000, "make");
    feed(&mut records, first.clone());
    let waiters = [wait(11), wait(12)];
    for id in waiters {
        assert_eq!(
            records.answer(id, None, true),
            SessionCommandResultResult::of(CommandResultState::Running, 1)
        );
    }

    // The same command runs again before either waiter reads the first result.
    feed(&mut records, end(&first, 10, 7));
    let second = start(5, 1_010, "make");
    feed(&mut records, second.clone());
    feed(&mut records, end(&second, 1, 23));
    let later = records.standing(2);
    assert_eq!(later.state, CommandResultState::Ended);
    assert_eq!(later.exit_status, Nullable::some(U64::new(23)));

    let expected = SessionCommandResultResult {
        state: CommandResultState::Ended,
        serial: Nullable::some(U64::new(1)),
        exit_status: Nullable::some(U64::new(7)),
        duration_ms: Nullable::some(DurationMs::new(10)),
        started_at_ms: Nullable::some(TimestampMs::new(1_000)),
        ended_at_ms: Nullable::some(TimestampMs::new(1_010)),
    };
    for id in waiters {
        assert_eq!(records.answer(id, Some(1), true), expected);
        // A read by serial alone can succeed even if the binding was lost.
        assert_eq!(records.answer(id, None, true), expected);
    }
}

#[test]
fn a_wait_that_asks_in_privacy_mode_binds_to_nothing_and_never_binds_later() {
    let mut records = CommandRecords::default();
    assert_eq!(
        records.answer(wait(1), None, false),
        only(CommandResultState::Gone)
    );
    // Privacy mode is off now and a command runs; the repeat of the first question gets no binding.
    feed(&mut records, start(1, 1_000, "one"));
    assert_eq!(
        records.answer(wait(1), None, true),
        only(CommandResultState::Gone)
    );
    // A wait of its own binds as usual.
    assert_eq!(
        records.answer(wait(2), None, true),
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );
}

#[test]
fn a_wait_bound_before_privacy_mode_is_gone_from_then_on_and_is_never_bound_again() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(1, 1_000, "deploy"));
    assert_eq!(
        records.answer(wait(1), None, true).state,
        CommandResultState::Running
    );

    let removed = CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    assert_eq!(removed.records, 1);
    assert_eq!(
        records.answer(wait(1), Some(1), false),
        only(CommandResultState::Gone),
        "no answer leaves while privacy mode is on"
    );
    // Privacy mode is off again and a later command runs: the wait is still the first one's.
    feed(&mut records, start(2, 2_000, "later"));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone)
    );
    assert_eq!(
        records.answer(wait(1), None, true),
        only(CommandResultState::Gone)
    );
}

#[test]
fn a_command_that_runs_without_being_kept_binds_a_wait_to_nothing() {
    let mut records = CommandRecords::default();
    feed_private(&mut records, start(1, 1_000, "secret"));
    assert!(records.withheld_runs());
    assert_eq!(
        records.answer(wait(1), None, true),
        only(CommandResultState::Gone),
        "a running command that is not kept is not the idle baseline"
    );
}

#[test]
fn a_wait_that_more_waits_bound_after_is_still_answered_from_the_records_for_its_serial() {
    let mut records = CommandRecords::default();
    let running = start(1, 1_000, "one");
    feed(&mut records, running.clone());
    assert_eq!(
        records.answer(wait(0), None, true).state,
        CommandResultState::Running
    );
    // More waits than the worker remembers bind after it, and one more.
    for n in 1..=257 {
        records.answer(wait(n), None, true);
    }
    assert_eq!(
        records.answer(wait(0), Some(1), true),
        SessionCommandResultResult::of(CommandResultState::Running, 1),
        "a long wait does not end because other waits came"
    );
    feed(&mut records, end(&running, 10, 3));
    let ended = records.answer(wait(0), Some(1), true);
    assert_eq!(ended.state, CommandResultState::Ended);
    assert_eq!(ended.exit_status.0.map(U64::get), Some(3));
    // The repeat of a first question names no serial. A wait whose binding the worker dropped binds
    // again, as a new wait, to what runs then: the limit that the documents name.
    assert_eq!(
        records.answer(wait(0), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );
    assert_eq!(
        records.answer(wait(257), Some(1), true).state,
        CommandResultState::Ended
    );
}

#[test]
fn a_command_the_time_boundary_leaves_out_has_no_record_no_binding_and_no_end_for_a_wait() {
    let mut records = CommandRecords::default();
    // Privacy mode turned off at 1000, and a wait binds at rest to the next command.
    records.note_resumed(TimestampMs::new(1_000));
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 1)
    );

    // A command accepted before the turn-off reports its start after it: the start is left out.
    let late = start(5, 900, "private");
    assert_eq!(feed_at(&mut records, late.clone(), 2_000), None);
    assert_eq!(records.retained(), 0, "it has no record");
    assert!(records.withheld_runs(), "a command runs that is not kept");
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "the bound wait learns nothing of it"
    );
    assert_eq!(
        records.answer(wait(2), None, true),
        only(CommandResultState::Gone),
        "a wait that asks while it runs binds to nothing"
    );

    // Its end is left out whatever the clock says, and the failure goes to the attention store once.
    let late_end = end(&late, 5, 3);
    assert_eq!(
        feed_at(&mut records, late_end.clone(), 2_000),
        Some(U64::new(3))
    );
    assert_eq!(feed_at(&mut records, late_end, 2_000), None);
    assert_eq!(records.retained(), 0);
    assert!(!records.withheld_runs());
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "its end is no end for the wait"
    );

    // The next command after the moment is kept and has the next serial, never the waiter's.
    let kept = start(6, 1_500, "make");
    assert_eq!(feed_at(&mut records, kept.clone(), 2_000), None);
    assert_eq!(records.running(), Some(2));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "the wait bound before the left-out command never reads the one that is kept"
    );
    feed_at(&mut records, end(&kept, 10, 0), 2_000);
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone)
    );
    assert_eq!(states(&records, 2), CommandResultState::Ended);
}

#[test]
fn a_kept_start_whose_end_the_clock_leaves_out_is_gone_at_once_and_never_an_end() {
    let mut records = CommandRecords::default();
    records.note_resumed(TimestampMs::new(1_000));
    let running = start(7, 1_500, "make");
    assert_eq!(feed_at(&mut records, running.clone(), 2_000), None);
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    // The clock stepped back: the end, which carries the start's stamp, is taken at 1400.
    assert_eq!(
        feed_at(&mut records, end(&running, 10, 3), 1_400),
        Some(U64::new(3)),
        "the failure still goes to the attention store"
    );
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "the record stays without an end, and it is gone at once, not running"
    );
    assert_eq!(records.running(), None);

    // The end again, with the clock past the stamp: the mark keeps it out, and no poll reads an end.
    assert_eq!(feed_at(&mut records, end(&running, 10, 3), 2_500), None);
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone)
    );
    assert_eq!(records.standing(1), only(CommandResultState::Gone));

    // A wait that binds now is bound to the next command.
    assert_eq!(
        records.answer(wait(2), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );
}

#[test]
fn a_command_given_up_because_its_end_was_left_out_stays_gone_when_a_report_of_an_earlier_line_comes()
 {
    let mut records = CommandRecords::default();
    records.note_resumed(TimestampMs::new(1_000));
    let running = start(7, 1_500, "make");
    assert_eq!(feed_at(&mut records, running.clone(), 2_000), None);
    assert_eq!(states(&records, 1), CommandResultState::Running);
    // The clock stepped back: the end, which carries the start's stamp, is left out.
    assert_eq!(
        feed_at(&mut records, end(&running, 10, 3), 1_400),
        Some(U64::new(3))
    );
    assert_eq!(states(&records, 1), CommandResultState::Gone);

    // A kept end of line 6 is outside the order that a shell reports in, which only goes up: it is
    // of the third kind and leaves the newest line at 7, with its mark. The command stays gone:
    // nothing that comes after the mark brings it back, and its own end completes nothing.
    assert_eq!(
        feed_at(&mut records, end(&start(6, 1_200, "x"), 5, 0), 2_500),
        None
    );
    assert_eq!(
        states(&records, 1),
        CommandResultState::Gone,
        "a report of an earlier line does not bring the command back as running"
    );
    assert_eq!(records.running(), None);
    assert_eq!(
        records.line(),
        Some(PromptGeneration::new(7)),
        "the report of line 6 did not move the newest line"
    );
    assert!(records.line_left_out(), "and the mark of line 7 stands");
    assert_eq!(
        feed_at(&mut records, end(&running, 10, 3), 2_600),
        None,
        "the end of line 7 is left out by the mark and gives no second notice"
    );
    assert_eq!(
        records.standing(1),
        only(CommandResultState::Gone),
        "and its end, taken now, is no end of it"
    );
}

#[test]
fn the_late_end_of_a_command_that_a_stray_end_of_a_later_line_gave_up_completes_nothing() {
    let mut records = CommandRecords::default();
    let running = start(5, 1_000, "sleep");
    feed(&mut records, running.clone());
    assert_eq!(states(&records, 1), CommandResultState::Running);

    // An end with no start, for line 6: the shell went on from the command that ran.
    feed(&mut records, end(&start(6, 2_000, "stray"), 5, 0));
    assert_eq!(states(&records, 1), CommandResultState::Gone);

    // The end of line 5 arrives late, after the shell went on to line 6. No command runs, so it is
    // of the third kind: it completes nothing, and the command that was given up stays gone.
    assert_eq!(
        feed(&mut records, end(&running, 10, 3)),
        Some(U64::new(3)),
        "the failure still goes to the attention store"
    );
    assert_eq!(
        records.standing(1),
        only(CommandResultState::Gone),
        "a command that was given up never reads as ended"
    );
    assert_eq!(records.running(), None);
}

#[test]
fn a_wait_bound_to_the_next_serial_never_reads_a_later_command_after_more_waits_than_the_worker_holds()
 {
    let mut records = CommandRecords::default();
    records.note_resumed(TimestampMs::new(1_000));
    // A command that was kept is given up: its end is left out by the clock.
    let running = start(7, 1_500, "make");
    feed_at(&mut records, running.clone(), 2_000);
    feed_at(&mut records, end(&running, 10, 3), 1_400);
    assert_eq!(records.running(), None);
    // A kept end of line 6, which is below the newest line 7: it is of the third kind and outside
    // the order that a shell reports in. No wait is bound yet, so it spends no serial.
    feed_at(&mut records, end(&start(6, 1_200, "x"), 5, 0), 2_500);
    // A wait binds at rest to the next serial.
    assert_eq!(
        records.answer(wait(0), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );
    // Then as many waits bind as the worker remembers: the first wait's binding is dropped. They
    // bind to the next serial too, for nothing runs.
    for n in 1..=256 {
        records.answer(wait(n), None, true);
    }
    // Privacy mode turns on: the serial that the waits hold is spent, and no command takes it.
    CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    assert_eq!(
        records.next_serial(),
        3,
        "the serial that the newer waits hold is spent, though the first wait's binding is dropped"
    );
    assert_eq!(feed_at(&mut records, start(8, 3_000, "later"), 4_000), None);
    assert_eq!(records.running(), Some(3));
    assert_eq!(
        records.answer(wait(0), Some(2), true),
        only(CommandResultState::Gone),
        "the first wait reads the command that was kept after it as no command of its own"
    );
}

#[test]
fn a_start_again_of_a_line_given_up_by_a_later_end_spends_the_serial_a_wait_holds() {
    let mut records = CommandRecords::default();
    let first = start(5, 1_000, "make");
    feed(&mut records, first.clone());
    // An end with no start, for line 6: the shell went on, and the command of line 5 is given up.
    feed(&mut records, end(&start(6, 2_000, "stray"), 5, 0));
    assert_eq!(states(&records, 1), CommandResultState::Gone);
    // A wait binds at rest to the serial the next command to start will have.
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );

    // The start of line 5 arrives again, late, with the stamp of the first start. Line 5 is not
    // above the newest line 6, so it is of the third kind: it starts no command and spends the
    // serial the wait holds, so the wait never reads the command of line 5 as its own.
    feed(&mut records, start(5, 1_000, "make again"));
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone),
        "the wait never reads the late repeat of a start as the command it waits for"
    );

    // The end of the first command arrives. It is no end of the command that the wait meant.
    feed(&mut records, end(&first, 10, 3));
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone),
        "the end of the command that was given up is no end for the wait"
    );
    assert_eq!(states(&records, 1), CommandResultState::Gone);
}

#[test]
fn a_start_again_of_a_line_given_up_by_a_later_start_spends_the_serial_a_wait_holds() {
    let mut records = CommandRecords::default();
    let five = start(5, 1_000, "five");
    feed(&mut records, five.clone());
    // Line 6 starts and ends: the command of line 5 is given up, and the newest serial has ended.
    let six = start(6, 2_000, "six");
    feed(&mut records, six.clone());
    feed(&mut records, end(&six, 10, 0));
    assert_eq!(states(&records, 1), CommandResultState::Gone);
    assert_eq!(states(&records, 2), CommandResultState::Ended);
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 3)
    );

    // The start of line 5 arrives again, with the stamp of the first start. Line 5 is below the
    // newest line 6, so it is of the third kind: it takes no serial and spends the serial 3 that
    // the wait holds.
    feed(&mut records, start(5, 1_000, "five again"));
    assert_eq!(
        records.answer(wait(1), Some(3), true),
        only(CommandResultState::Gone),
        "the wait never reads the late repeat of a start as the command it waits for"
    );

    feed(&mut records, end(&five, 10, 3));
    assert_eq!(
        records.answer(wait(1), Some(3), true),
        only(CommandResultState::Gone),
        "the end of the command that was given up is no end for the wait"
    );
    assert_eq!(states(&records, 1), CommandResultState::Gone);
}

#[test]
fn an_end_with_no_start_spends_the_serial_a_wait_holds() {
    let mut records = CommandRecords::default();
    // A shell sends no report of a start. A wait binds at rest to the serial the next command to
    // start will have.
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 1)
    );
    // The end of a command whose start was never seen: no serial, and no record to complete.
    assert_eq!(
        feed(&mut records, end(&start(4, 1_000, "stray"), 5, 0)),
        None
    );
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "the wait cannot tell which command is meant once a command ended with no start"
    );
    assert_eq!(
        records.next_serial(),
        2,
        "the serial the wait holds is spent"
    );

    // The next command to start is not the wait's.
    let next = start(5, 2_000, "next");
    feed(&mut records, next.clone());
    assert_eq!(records.running(), Some(2));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "the wait never reads the command that starts after the end with no start"
    );
    feed(&mut records, end(&next, 10, 3));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "and never its end"
    );
    assert_eq!(states(&records, 2), CommandResultState::Ended);

    // A second end of a line whose command ended already, with another block. No command runs
    // and its line is not above the newest line, so it is of the third kind: it keeps nothing and
    // spends the serial that a wait holds.
    let mut records = CommandRecords::default();
    let ran = start(20, 1_000, "make");
    feed(&mut records, ran.clone());
    feed(&mut records, end(&ran, 5, 0));
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );
    feed(&mut records, end(&ran, 9, 0));
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone),
        "an end that cannot be placed leaves the wait with no command it can tell"
    );
    feed(&mut records, start(21, 2_000, "next"));
    assert_eq!(records.running(), Some(3));
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone),
        "the wait never reads the command that starts after it"
    );
}

#[test]
fn an_end_that_arrives_again_completes_no_later_command() {
    let mut records = CommandRecords::default();
    let first = start(3, 1_000, "one");
    feed(&mut records, first.clone());
    let first_end = end(&first, 10, 3);
    assert_eq!(
        feed(&mut records, first_end.clone()),
        Some(U64::new(3)),
        "a failure is the attention store's, once"
    );
    assert_eq!(states(&records, 1), CommandResultState::Ended);

    // The next command is a new line, and it runs.
    let second = start(4, 2_000, "two");
    feed(&mut records, second.clone());
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::Running, 2)
    );

    // The end of the first command arrives again. It carries another line and another stamp than
    // the command that runs, so it completes nothing: the second command still runs.
    let repeated = feed(&mut records, first_end);
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        SessionCommandResultResult::of(CommandResultState::Running, 2),
        "the repeat of the end of the first command is no end of the second"
    );
    assert_eq!(
        repeated, None,
        "and its failure goes to the attention store once"
    );
    assert_eq!(records.running(), Some(2));
    let kept = records.standing(1);
    assert_eq!(kept.state, CommandResultState::Ended);
    assert_eq!(
        kept.exit_status.as_ref().map(|status| status.get()),
        Some(3),
        "the first command keeps its own status"
    );

    // The end of the second command completes it, with its own status and duration.
    feed(&mut records, end(&second, 20, 0));
    let ended = records.answer(wait(1), Some(2), true);
    assert_eq!(ended.state, CommandResultState::Ended);
    assert_eq!(
        ended.exit_status.as_ref().map(|status| status.get()),
        Some(0)
    );
    assert_eq!(
        ended.duration_ms.as_ref().map(|duration| duration.get()),
        Some(20)
    );
}

#[test]
fn a_start_of_a_line_whose_command_was_given_up_takes_no_serial() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(1, 1_000, "one"));
    // An end with no start, for line 2: the shell went on, and the command of line 1 is given up.
    feed(&mut records, end(&start(2, 2_000, "stray"), 5, 0));
    assert_eq!(states(&records, 1), CommandResultState::Gone);

    // Line 1 starts again, with its stamp. The shell went past that line, so this is no command
    // that runs: it takes no serial, and the serial the next command will have is not given.
    feed(&mut records, start(1, 1_000, "again"));
    assert_eq!(
        states(&records, 1),
        CommandResultState::Gone,
        "the command that was given up stays gone"
    );
    assert_eq!(
        states(&records, 2),
        CommandResultState::NoneYet,
        "the start of a line that was taken before has no serial of its own"
    );
    assert_eq!(records.running(), None);
    assert_eq!(records.next_serial(), 2);
}

#[test]
fn the_end_of_the_first_command_is_no_end_for_a_wait_that_binds_after_its_start_came_again() {
    let mut records = CommandRecords::default();
    let first = start(5, 1_000, "make");
    feed(&mut records, first.clone());
    // An end with no start, for line 6: the shell went on, and the command of line 5 is given up.
    feed(&mut records, end(&start(6, 2_000, "stray"), 5, 0));
    assert_eq!(states(&records, 1), CommandResultState::Gone);

    // The start of line 5 arrives again, late, with its stamp, while no wait is bound. The shell
    // went past that line, so no command starts and no serial is taken.
    feed(&mut records, start(5, 1_000, "make again"));
    assert_eq!(
        records.running(),
        None,
        "a start of a line that the shell went past starts no command"
    );

    // A wait binds now, at rest, to the serial the next command to start will have.
    let bound = records.answer(wait(1), None, true);
    assert_eq!(serial_of(&bound), Some(2));

    // The end of the first command arrives. It is no end of the command that the wait meant.
    feed(&mut records, end(&first, 10, 3));
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone),
        "the wait never reads the end of the first command as its own"
    );
    assert_eq!(states(&records, 1), CommandResultState::Gone);
}

#[test]
fn a_start_of_a_new_line_after_a_stray_end_takes_the_serial_a_wait_at_rest_holds() {
    let mut records = CommandRecords::default();
    feed(&mut records, start(5, 1_000, "make"));
    // An end with no start, for line 6: the command of line 5 is given up.
    feed(&mut records, end(&start(6, 2_000, "stray"), 5, 0));
    assert_eq!(states(&records, 1), CommandResultState::Gone);
    // A wait binds at rest to the serial the next command to start will have.
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );

    // A start of line 7 is a new line: it is the command the wait meant, with the serial it holds.
    let seven = start(7, 3_000, "next");
    feed(&mut records, seven.clone());
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        SessionCommandResultResult::of(CommandResultState::Running, 2)
    );
    feed(&mut records, end(&seven, 10, 4));
    let ended = records.answer(wait(1), Some(2), true);
    assert_eq!(ended.state, CommandResultState::Ended);
    assert_eq!(
        ended.exit_status.as_ref().map(|status| status.get()),
        Some(4),
        "the wait reads the end of its own command"
    );
}

#[test]
fn a_start_of_a_line_the_shell_went_past_spends_the_serial_a_wait_at_rest_holds() {
    let mut records = CommandRecords::default();
    let five = start(5, 1_000, "five");
    feed(&mut records, five.clone());
    let six = start(6, 2_000, "six");
    feed(&mut records, six.clone());
    assert_eq!(states(&records, 1), CommandResultState::Gone);
    // The end of line 5 arrives late, below the newest line 6: it is of the third kind and
    // completes nothing. The end of line 6 ends the command that runs.
    feed(&mut records, end(&five, 10, 0));
    feed(&mut records, end(&six, 10, 0));
    assert_eq!(states(&records, 1), CommandResultState::Gone);
    assert_eq!(states(&records, 2), CommandResultState::Ended);
    // A wait binds at rest to the serial the next command to start will have.
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 3)
    );

    // The start of line 5 arrives again, with its stamp. The shell went past that line, so it is of
    // the third kind: it starts no command, and it spends the serial the wait holds.
    feed(&mut records, start(5, 1_000, "five again"));
    assert_eq!(
        records.running(),
        None,
        "a start of a line that the shell went past starts no command"
    );
    assert_eq!(
        records.next_serial(),
        4,
        "the serial the wait holds is spent"
    );
    assert_eq!(
        records.answer(wait(1), Some(3), true),
        only(CommandResultState::Gone)
    );
}

#[test]
fn a_late_end_of_an_earlier_line_keeps_nothing_and_spends_the_serial_a_wait_at_rest_holds() {
    let mut records = CommandRecords::default();
    let four = start(4, 1_000, "make");
    feed(&mut records, four.clone());
    let four_end = end(&four, 10, 0);
    feed(&mut records, four_end.clone());
    assert_eq!(records.retained(), 1);
    // A wait binds at rest to the serial the next command to start will have.
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );

    // The end of an earlier line arrives, late, and its start is not held. The line is below the
    // newest line 4, so this report is outside the order that a shell reports in and is of the
    // third kind: it keeps nothing and takes no serial.
    assert_eq!(feed(&mut records, end(&start(3, 500, "late"), 5, 0)), None);
    assert_eq!(
        records.retained(),
        1,
        "a report of an earlier line keeps no record"
    );
    assert_eq!(records.newest(), Some(&four_end));
    // A report of the third kind spends the serial the wait holds, so the wait reads gone and never
    // reads the next command as its own.
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone)
    );
    assert_eq!(records.next_serial(), 3);

    // The next command starts with the next serial, never the wait's.
    feed(&mut records, start(5, 2_000, "next"));
    assert_eq!(records.running(), Some(3));
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone)
    );
}

#[test]
fn a_second_end_of_a_command_that_ended_leaves_its_answer_and_spends_the_serial_a_wait_holds() {
    let mut records = CommandRecords::default();
    let ran = start(20, 1_000, "make");
    feed(&mut records, ran.clone());
    feed(&mut records, end(&ran, 5, 0));
    // A wait binds at rest to the serial the next command to start will have.
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 2)
    );

    // A second end of the same line, with another status and duration: it is outside the order
    // that a shell reports in. It completes nothing, so the command that ended keeps its answer.
    assert_eq!(feed(&mut records, end(&ran, 9, 7)), None);
    let kept = records.standing(1);
    assert_eq!(
        kept.state,
        CommandResultState::Ended,
        "the command that ended keeps its answer"
    );
    assert_eq!(
        kept.exit_status.as_ref().map(|status| status.get()),
        Some(0)
    );
    assert_eq!(
        kept.duration_ms.as_ref().map(|duration| duration.get()),
        Some(5)
    );

    // The second end is of the third kind: no command runs and its line is not above the newest
    // line. It spends the serial the wait holds, so the wait reads gone, as it does for every
    // report about no command that runs.
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone)
    );
    assert_eq!(records.next_serial(), 3);
    feed(&mut records, start(21, 2_000, "next"));
    assert_eq!(records.running(), Some(3));
    assert_eq!(
        records.answer(wait(1), Some(2), true),
        only(CommandResultState::Gone),
        "the wait never reads the command that starts after it"
    );
}

#[test]
fn a_report_belongs_to_the_command_that_runs_only_by_its_line_and_its_stamp_together() {
    let mut records = CommandRecords::default();
    let running = start(5, 1_000, "make");
    feed(&mut records, running.clone());
    assert_eq!(states(&records, 1), CommandResultState::Running);

    // An end that carries the line of the command that runs and another stamp is no end of it.
    assert_eq!(
        feed(&mut records, end(&start(5, 1_500, "make"), 10, 3)),
        Some(U64::new(3)),
        "the failure still goes to the attention store"
    );
    assert_eq!(
        states(&records, 1),
        CommandResultState::Running,
        "an end with the line of the command and another stamp is not its end"
    );
    // An end that carries the stamp of the command that runs and another line is no end of it.
    assert_eq!(
        feed(&mut records, end(&start(4, 1_000, "make"), 10, 3)),
        Some(U64::new(3))
    );
    assert_eq!(
        states(&records, 1),
        CommandResultState::Running,
        "an end with the stamp of the command and another line is not its end"
    );

    // A start with the line of the command and another stamp is no continuation of it.
    feed(&mut records, start(5, 1_500, "make other"));
    assert_eq!(
        records.newest().map(|block| block.command.as_str()),
        Some("make"),
        "a start with another stamp does not replace the text"
    );
    // A start with its stamp and another line is no continuation of it either.
    feed(&mut records, start(4, 1_000, "make four"));
    assert_eq!(
        records.newest().map(|block| block.command.as_str()),
        Some("make"),
        "a start with another line does not replace the text"
    );
    assert_eq!(states(&records, 1), CommandResultState::Running);
    assert_eq!(records.retained(), 1, "none of the four made a record");
    assert_eq!(records.next_serial(), 2, "none of the four took a serial");

    // Outside the shell's order, even a left-out report with another stamp gives nothing up.
    let mut private = CommandRecords::default();
    feed(&mut private, running.clone());
    assert_eq!(
        feed_private(&mut private, end(&start(5, 1_500, "other"), 10, 3)),
        Some(U64::new(3))
    );
    assert_eq!(private.running(), Some(1));

    // The start with the line and the stamp of the command that runs is its continuation, and its
    // end completes it.
    feed(&mut records, start(5, 1_000, "make more"));
    assert_eq!(
        records.newest().map(|block| block.command.as_str()),
        Some("make more")
    );
    assert_eq!(records.running(), Some(1));
    feed(&mut records, end(&running, 10, 0));
    assert_eq!(states(&records, 1), CommandResultState::Ended);
}

#[test]
fn a_left_out_end_of_a_new_line_spends_the_serial_a_wait_at_rest_holds() {
    let mut records = CommandRecords::default();
    // A wait binds at rest to the serial the next command to start will have.
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::NoneYet, 1)
    );

    // An end with no start of a new line, left out by the records: no record and no serial.
    assert_eq!(
        feed_private(&mut records, end(&start(3, 1_000, "secret"), 5, 0)),
        None
    );
    assert_eq!(records.retained(), 0);
    assert_eq!(
        records.next_serial(),
        2,
        "the serial the wait holds is spent"
    );
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone)
    );

    // The next command that is kept has the next serial, never the wait's.
    feed(&mut records, start(4, 2_000, "kept"));
    assert_eq!(records.running(), Some(2));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone)
    );
}

#[test]
fn a_left_out_end_of_a_new_line_gives_its_failure_to_the_attention_store_once() {
    let mut records = CommandRecords::default();
    // An end with no start of a new line, left out by the records: it keeps nothing, and its
    // failure goes to the attention store.
    assert_eq!(
        feed_private(&mut records, end(&start(3, 1_000, "secret"), 5, 7)),
        Some(U64::new(7))
    );
    assert_eq!(records.retained(), 0);
    assert!(!records.withheld_runs(), "the line ended");

    // The same end again names the line that ended: its failure is not told twice.
    assert_eq!(
        feed_private(&mut records, end(&start(3, 1_000, "secret"), 5, 7)),
        None
    );
}

/// An end with no start for `line`: the shell's own end, which makes a record with no serial.
fn end_with_no_start(line: u64) -> RootCommandBlockParams {
    end(&start(line, 10_000 + line, "stray"), 1, 0)
}

#[test]
fn a_command_that_sixty_four_later_records_push_out_is_gone_and_a_start_of_its_line_takes_no_serial()
 {
    let mut records = CommandRecords::default();
    let running = start(5, 1_000, "sleep");
    feed(&mut records, running.clone());
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    // An end with no start for line 6 begins a new line: the command that runs is given up first,
    // before any record is pushed out, so it never reads as running while it can still be lost.
    assert_eq!(feed(&mut records, end_with_no_start(6)), None);
    assert_eq!(
        states(&records, 1),
        CommandResultState::Gone,
        "a report of a new line gives the command that runs up"
    );
    assert_eq!(records.running(), None);
    assert_eq!(records.retained(), 2);

    // Sixty-two later lines more fill the records, and the 64th later record pushes the first
    // record out. Nothing but a report of a new line keeps a record.
    for line in 7..=68 {
        assert_eq!(feed(&mut records, end_with_no_start(line)), None);
    }
    assert_eq!(
        records.retained(),
        64,
        "the records are full, none is pushed out yet"
    );
    assert_eq!(feed(&mut records, end_with_no_start(69)), None);
    assert_eq!(
        records.retained(),
        64,
        "the 64th later record pushed the first out"
    );
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone),
        "a command that was pushed out reads gone"
    );

    // The start of line 5 arrives again, with its stamp, after its record was pushed out. The
    // shell went past that line, so it starts no command and takes no serial.
    feed(&mut records, start(5, 1_000, "sleep again"));
    assert_eq!(
        records.running(),
        None,
        "a start of a line whose record was pushed out starts no command"
    );
    assert_eq!(records.next_serial(), 2, "and it takes no serial");

    // Its late end arrives: it completes nothing, and the failure goes to the attention store.
    assert_eq!(
        feed(&mut records, end(&running, 10, 3)),
        Some(U64::new(3)),
        "the failure still goes to the attention store"
    );
    assert_eq!(records.next_serial(), 2, "the late end took no serial");
    assert_eq!(states(&records, 2), CommandResultState::NoneYet);

    // The next command is a new line and has the next serial, never the first command's.
    feed(&mut records, start(70, 30_000, "next"));
    assert_eq!(records.running(), Some(2));
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        only(CommandResultState::Gone)
    );
}

#[test]
fn a_kept_running_line_stays_running_when_a_report_of_an_earlier_line_is_left_out() {
    let mut records = CommandRecords::default();
    records.note_resumed(TimestampMs::new(1_000));
    let running = start(5, 1_500, "make");
    assert_eq!(feed_at(&mut records, running.clone(), 2_000), None);
    assert_eq!(
        records.answer(wait(1), None, true),
        SessionCommandResultResult::of(CommandResultState::Running, 1)
    );

    // A start of line 3 that the time boundary leaves out: the command was accepted before the
    // turn-off. The line counter only goes up, so a start of line 3 after line 5 is outside the
    // order that a shell reports in. It is of the third kind: it gives up nothing of the command
    // that runs and leaves the newest line at 5, which is not marked.
    assert_eq!(feed_at(&mut records, start(3, 900, "private"), 2_000), None);
    assert_eq!(records.retained(), 1, "the left out start has no record");
    assert_eq!(
        records.answer(wait(1), Some(1), true),
        SessionCommandResultResult::of(CommandResultState::Running, 1),
        "the command of line 5 still runs"
    );
    assert_eq!(records.running(), Some(1));
    assert_eq!(
        records.answer(wait(2), None, true),
        SessionCommandResultResult::of(CommandResultState::Running, 1),
        "a wait that binds after the stray start reads the command as running"
    );

    // Its end is the end of the command that runs.
    assert_eq!(feed_at(&mut records, end(&running, 10, 0), 2_500), None);
    let ended = records.answer(wait(1), Some(1), true);
    assert_eq!(ended.state, CommandResultState::Ended);
    assert_eq!(
        ended.exit_status.as_ref().map(|status| status.get()),
        Some(0)
    );
}

/// The twenty-four reports of the closing case: a start or an end of line 1, 2 or 3, taken with the
/// worker's clock ahead of the stamp or behind it, where the clock leaves the report out, and
/// carrying the stamp of the first report of its line or another stamp.
#[derive(Clone, Copy)]
struct Report {
    line: u64,
    ends: bool,
    clock_behind: bool,
    other_stamp: bool,
}

const REPORTS: usize = 24;
const STEPS: usize = 5;

fn report_of(code: usize) -> Report {
    Report {
        line: 1 + (code % 3) as u64,
        ends: (code / 3) % 2 == 1,
        clock_behind: (code / 6) % 2 == 1,
        other_stamp: code / 12 == 1,
    }
}

/// The stamp that the report taken at `step` for `line` carries when it is the first report of its
/// line in a sequence: no two steps share one.
fn stamp_of(line: u64, step: usize) -> u64 {
    1_000 + 100 * line + step as u64
}

/// The step of the first report of `line` among the steps taken so far, or `step` when there is
/// none. A shell stamps a command once, so a report of a line in a sequence carries the stamp of
/// the first report of that line, a start and an end alike, unless it asks for another stamp.
fn first_step_of(taken: &[(u64, bool, bool)], line: u64, step: usize) -> usize {
    taken
        .iter()
        .position(|(held, _, _)| *held == line)
        .unwrap_or(step)
}

/// The stamp that `report` carries at `step`, after the steps `taken`: the stamp of the first
/// report of its line, or fifty more when the report asks for another stamp.
fn stamp_for(report: Report, taken: &[(u64, bool, bool)], step: usize) -> u64 {
    let first = stamp_of(report.line, first_step_of(taken, report.line, step));
    if report.other_stamp {
        first + 50
    } else {
        first
    }
}

/// Whether every report of the sequence that `code` stands for that asks for another stamp comes
/// after an earlier report of its line: the first report of a line has no stamp to differ from.
fn names_no_other_stamp_before_its_line(code: usize) -> bool {
    let mut seen = 0_u8;
    for step in 0..STEPS {
        let report = report_of(code / REPORTS.pow(step as u32) % REPORTS);
        if report.other_stamp && seen & (1_u8 << report.line) == 0 {
            return false;
        }
        seen |= 1_u8 << report.line;
    }
    true
}

/// Describes the sequence that `code` stands for, for a failure's message.
fn describe(code: usize) -> String {
    (0..STEPS)
        .map(|step| {
            let report = report_of(code / REPORTS.pow(step as u32) % REPORTS);
            format!(
                "{} {} ({}{})",
                if report.ends { "end" } else { "start" },
                report.line,
                if report.clock_behind {
                    "clock behind"
                } else {
                    "clock ahead"
                },
                if report.other_stamp {
                    ", other stamp"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every sequence of five reports from the twenty-four above, each taken as a session takes it. The
/// first report of a line carries that line's stamp, so a start and an end of one command carry one
/// stamp, as a shell's bridge sends them. A later report of the line carries that stamp or another.
/// The sequences include orders that a bridge never sends: ends before starts, repeated starts and
/// ends, a start after an end, a report of an older line, and a report of the running line with
/// another stamp. After each step the case holds two laws of the answers: a serial that read `gone`
/// reads `gone` from then on, and an `ended` answer holds the status, the start and the duration of
/// a kept end of the command's own line, with its first stamp, taken after the command started and
/// before the next serial was given.
///
/// What it does not catch: a mutant that makes every serial read `running`, or every serial read
/// `gone`, in every sequence keeps both laws, because neither law says when a command must end or
/// must be gone. It asks `standing` alone: it never calls `answer` or `running`, binds no wait (so
/// no serial is spent) and never removes the records. Its second law takes any later kept end of
/// the command's line, before the next serial was given, as the command's own. So it cannot see a
/// wait bound at rest, and it holds no text. The cases of each order above, and of the 256 newer
/// waits, hold those answers.
///
/// The loops have fixed counts, but one: the loop over the serials that stand runs to the product's
/// own `next_serial()`, which the assertion before it bounds to six.
#[test]
fn no_sequence_of_five_reports_brings_a_serial_back_or_gives_it_the_answer_of_another() {
    // Every sequence of five reports from the twenty-four: 24 to the power 5 codes. A report that
    // asks for another stamp before any report of its line is no sequence of its own, so those
    // codes are skipped and the rest run: 1 400 832 runs of five reports.
    let mut sequences = 0_u32;
    let mut skipped = 0_u32;
    for code in 0..REPORTS.pow(STEPS as u32) {
        if !names_no_other_stamp_before_its_line(code) {
            skipped += 1;
            continue;
        }
        let mut records = CommandRecords::default();
        records.note_resumed(TimestampMs::new(1_000));
        // What each step took: its line, whether it was an end, and whether the records kept it.
        let mut taken: Vec<(u64, bool, bool)> = Vec::new();
        // The serials that a kept start gave, with the line and the step of the start.
        let mut born: Vec<(u64, u64, usize)> = Vec::new();
        // The serials that answered `gone` once.
        let mut gone: Vec<u64> = Vec::new();
        for step in 0..STEPS {
            let report = report_of(code / REPORTS.pow(step as u32) % REPORTS);
            let started = start(report.line, stamp_for(report, &taken, step), "make");
            let block = if report.ends {
                end(&started, 100 + step as u64, 1 + step as u64)
            } else {
                started
            };
            let now = if report.clock_behind { 1_050 } else { 9_000 };
            let next_before = records.next_serial();
            let admission = records.admit(&block, true, TimestampMs::new(now));
            records.take(block, admission);
            let kept = admission == Admission::Keep;
            taken.push((report.line, report.ends, kept));
            if kept && !report.ends && records.next_serial() > next_before {
                born.push((next_before, report.line, step));
            }
            assert!(
                records.next_serial() <= STEPS as u64 + 1,
                "the serials moved too far: {}",
                describe(code)
            );

            for serial in 1..records.next_serial() {
                let answer = records.standing(serial);
                assert!(
                    answer.state == CommandResultState::Gone || !gone.contains(&serial),
                    "serial {serial} read gone and reads {:?} after step {step}: {}",
                    answer.state,
                    describe(code)
                );
                match answer.state {
                    CommandResultState::Gone => {
                        if !gone.contains(&serial) {
                            gone.push(serial);
                        }
                    }
                    CommandResultState::Ended => {
                        // The answer holds an end that was kept, of the command's own line, taken
                        // after the command started and before another command took a serial.
                        let status = answer.exit_status.as_ref().map(|status| status.get());
                        let ending = status
                            .and_then(|status| usize::try_from(status).ok())
                            .and_then(|status| status.checked_sub(1))
                            .filter(|ending| *ending < taken.len())
                            .unwrap_or_else(|| {
                                panic!("serial {serial} ended with {status:?}: {}", describe(code))
                            });
                        let (line, ends, ending_kept) = taken[ending];
                        let own = born.iter().find(|(held, _, _)| *held == serial).copied();
                        let next_born = born
                            .iter()
                            .find(|(held, _, _)| *held == serial + 1)
                            .map(|(_, _, born_at)| *born_at);
                        assert!(
                            ends && ending_kept
                                && own.is_some_and(|(_, own_line, born_at)| {
                                    own_line == line
                                        && ending > born_at
                                        && next_born.is_none_or(|next| ending < next)
                                }),
                            "serial {serial} holds the end of step {ending}, which is not its own: {}",
                            describe(code)
                        );
                        let started_at = stamp_of(line, first_step_of(&taken, line, ending));
                        let ran = 100 + ending as u64;
                        assert_eq!(
                            answer.started_at_ms.as_ref().map(|at| at.get()),
                            Some(started_at),
                            "{}",
                            describe(code)
                        );
                        assert_eq!(
                            answer.duration_ms.as_ref().map(|duration| duration.get()),
                            Some(ran),
                            "{}",
                            describe(code)
                        );
                        assert_eq!(
                            answer.ended_at_ms.as_ref().map(|at| at.get()),
                            Some(started_at + ran),
                            "{}",
                            describe(code)
                        );
                    }
                    _ => {}
                }
            }
        }
        sequences += 1;
    }
    assert_eq!(sequences, 1_400_832, "every sequence ran");
    assert_eq!(
        sequences + skipped,
        REPORTS.pow(STEPS as u32) as u32,
        "every code was run or skipped"
    );
}

#[test]
fn a_removal_marks_the_newest_line_so_its_ending_is_left_out_whatever_its_stamp_says() {
    let mut records = CommandRecords::default();
    records.note_resumed(TimestampMs::new(1_000));
    let running = start(7, 1_500, "deploy");
    assert_eq!(feed_at(&mut records, running.clone(), 2_000), None);
    assert_eq!(records.running(), Some(1));

    CommandRecordsPrivacy::over(&mut records)
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removes");
    assert!(
        records.line_left_out(),
        "the removal marks the line of the command that ran"
    );
    // The clock is past the stamp, so only the mark keeps the ending out.
    assert_eq!(
        records.admit(&end(&running, 10, 0), true, TimestampMs::new(2_500)),
        Admission::LeaveOut,
        "the ending of a removed command is left out, whatever the clock says"
    );
}
