//! The receipt of an answer to an approval request reads what the agent's frames and the clock
//! show, and nothing else: each case drives receipts by values and a manual clock, for both
//! agents and for an allow and a decline, and checks the state after each event.

use std::time::Duration;

use kr_plugin_sdk::acp::AcpDialect;
use kr_protocol::receipt::ReceiptState::{Applied, Dispatching, Unknown};
use kr_transport::clock::{ContinuousClock, ContinuousInstant, ManualClock};
use kr_worker::acp::answer_receipt::ToolStatus::{Cancelled, Completed, Failed, InProgress};
use kr_worker::acp::answer_receipt::{ANSWER_DEADLINE, AnswerReceipt};
use kr_worker::acp::approval::Decision;

const COMBINATIONS: [(AcpDialect, Decision); 4] = [
    (AcpDialect::Gemini, Decision::Accept),
    (AcpDialect::Gemini, Decision::Decline),
    (AcpDialect::Qoder, Decision::Accept),
    (AcpDialect::Qoder, Decision::Decline),
];

/// Moves `clock` forward by `seconds` and reads it.
fn tick(clock: &ManualClock, seconds: u64) -> ContinuousInstant {
    clock.advance(Duration::from_secs(seconds));
    clock.now()
}

/// An allow is applied by an update of its call that shows the call ran, `in_progress` or
/// `completed`, for both agents.
#[test]
fn an_allow_is_applied_by_an_update_that_shows_its_call_ran() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(_, decision)| *decision == Decision::Accept)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        let now = tick(&clock, 1);
        assert_eq!(
            receipt.call_updated(InProgress, now),
            Some(Applied),
            "{who}: an in-progress update"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: after the in-progress update"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.call_updated(Completed, now),
            Some(Applied),
            "{who}: a completed update"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: after the completed update"
        );
    }
}

/// A call that failed or was cancelled is no evidence that the answer was used: the update ends
/// the wait with `unknown`, for both agents.
#[test]
fn a_call_that_failed_or_was_cancelled_is_no_evidence_and_ends_the_wait_with_unknown() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(_, decision)| *decision == Decision::Accept)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        let now = tick(&clock, 1);
        assert_eq!(
            receipt.call_updated(Failed, now),
            Some(Unknown),
            "{who}: a failed update"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after the failed update");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.call_updated(Cancelled, now),
            Some(Unknown),
            "{who}: a cancelled update"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: after the cancelled update"
        );
    }
}

/// A declined answer is never applied by an update of its call: a call that is running changes
/// nothing, and a call that is over ends the wait with `unknown`, for both agents.
#[test]
fn a_declined_answer_is_never_applied_by_an_update_of_its_call() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(_, decision)| *decision == Decision::Decline)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        let now = tick(&clock, 1);
        assert_eq!(
            receipt.call_updated(Failed, now),
            Some(Unknown),
            "{who}: a failed update"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after the failed update");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.call_updated(InProgress, now),
            None,
            "{who}: an in-progress update"
        );
        assert_eq!(
            receipt.state(),
            Dispatching,
            "{who}: after the in-progress update"
        );
        assert_eq!(
            receipt.call_updated(Completed, now),
            Some(Unknown),
            "{who}: a completed update after it"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: after the completed update"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a third new receipt");
        assert_eq!(
            receipt.call_updated(Cancelled, now),
            Some(Unknown),
            "{who}: a cancelled update"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: after the cancelled update"
        );
    }
}

/// Gemini takes the agent's next approval request and its reply to a prompt as evidence that the
/// answer was used when no cancel was sent, for an allow and for a decline, and a decline is not
/// applied at its dispatch.
#[test]
fn gemini_takes_the_next_request_and_the_reply_as_evidence_when_no_cancel_was_sent() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(dialect, _)| *dialect == AcpDialect::Gemini)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        let now = tick(&clock, 1);
        assert_eq!(
            receipt.next_request(now),
            Some(Applied),
            "{who}: the next request"
        );
        assert_eq!(receipt.state(), Applied, "{who}: after the next request");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.prompt_replied(now),
            Some(Applied),
            "{who}: the reply"
        );
        assert_eq!(receipt.state(), Applied, "{who}: after the reply");
    }
}

/// Qoder takes neither the next approval request nor the reply to a prompt as evidence: the reply
/// ends the wait with `unknown`, and the request changes nothing, for an allow and for a decline;
/// an allow that waited through a request is still applied by its call's update.
#[test]
fn qoder_takes_neither_the_next_request_nor_the_reply_as_evidence_and_the_reply_ends_the_wait() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(dialect, _)| *dialect == AcpDialect::Qoder)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        let now = tick(&clock, 1);
        assert_eq!(
            receipt.prompt_replied(now),
            Some(Unknown),
            "{who}: the reply"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after the reply");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(receipt.next_request(now), None, "{who}: the next request");
        assert_eq!(
            receipt.state(),
            Dispatching,
            "{who}: after the next request"
        );
    }

    let start = clock.now();
    let mut allow = AnswerReceipt::new(AcpDialect::Qoder, Decision::Accept, start);
    assert_eq!(allow.state(), Dispatching, "Qoder Accept: a new receipt");
    let now = tick(&clock, 1);
    assert_eq!(
        allow.next_request(now),
        None,
        "Qoder Accept: the next request"
    );
    assert_eq!(
        allow.state(),
        Dispatching,
        "Qoder Accept: the state after the next request"
    );
    assert_eq!(
        allow.call_updated(InProgress, now),
        Some(Applied),
        "Qoder Accept: an in-progress update after the request"
    );
    assert_eq!(
        allow.state(),
        Applied,
        "Qoder Accept: the state after an in-progress update after the request"
    );
}

/// A cancel sent after the dispatch stops Gemini's next request from being evidence and its reply
/// from being evidence, and the reply ends the wait with `unknown`; Qoder's reply ends the wait
/// with `unknown` as it did before.
#[test]
fn a_cancel_after_the_dispatch_stops_geminis_next_request_and_reply_being_evidence() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        receipt.cancel_sent();
        assert_eq!(receipt.state(), Dispatching, "{who}: after the cancel");
        let now = tick(&clock, 1);
        assert_eq!(
            receipt.prompt_replied(now),
            Some(Unknown),
            "{who}: the reply after the cancel"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after the reply");

        if dialect == AcpDialect::Gemini {
            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
            receipt.cancel_sent();
            assert_eq!(
                receipt.next_request(now),
                None,
                "{who}: the next request after the cancel"
            );
            assert_eq!(
                receipt.state(),
                Dispatching,
                "{who}: after the next request"
            );
            assert_eq!(
                receipt.prompt_replied(now),
                Some(Unknown),
                "{who}: the reply after the request"
            );
            assert_eq!(receipt.state(), Unknown, "{who}: after the second reply");
        }
    }
}

/// An update that shows the call ran is evidence after a cancel too, for both agents: a call runs
/// only after its permission is settled.
#[test]
fn an_update_that_shows_the_call_ran_is_evidence_after_a_cancel() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(_, decision)| *decision == Decision::Accept)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        receipt.cancel_sent();
        assert_eq!(receipt.state(), Dispatching, "{who}: after the cancel");
        let now = tick(&clock, 1);
        assert_eq!(
            receipt.call_updated(Completed, now),
            Some(Applied),
            "{who}: a completed update after the cancel"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: after the completed update"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        receipt.cancel_sent();
        assert_eq!(
            receipt.call_updated(InProgress, now),
            Some(Applied),
            "{who}: an in-progress update after the cancel"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: after the in-progress update"
        );
    }
}

/// The agent's end ends the wait with `unknown` and leaves an answer that was confirmed as it is,
/// for an allow and a decline of both agents.
#[test]
fn the_agents_end_ends_the_wait_with_unknown_and_leaves_a_confirmed_answer_as_it_is() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        assert_eq!(receipt.agent_ended(), Some(Unknown), "{who}: the end");
        assert_eq!(receipt.state(), Unknown, "{who}: after the end");
        assert_eq!(receipt.agent_ended(), None, "{who}: a second end");
        assert_eq!(receipt.state(), Unknown, "{who}: after the second end");

        if decision == Decision::Accept {
            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
            let now = tick(&clock, 1);
            assert_eq!(
                receipt.call_updated(InProgress, now),
                Some(Applied),
                "{who}: an in-progress update before the end"
            );
            assert_eq!(
                receipt.state(),
                Applied,
                "{who}: the state after an in-progress update before the end"
            );
            assert_eq!(receipt.agent_ended(), None, "{who}: the end after it");
            assert_eq!(receipt.state(), Applied, "{who}: after the end");
        }
    }
}

/// The deadline is 300 seconds after the dispatch, judged by the readings alone and whatever
/// the traffic was: a quiet period closes nothing, one second short of the deadline the receipt
/// still waits, and at exactly 300 seconds it reads `unknown`, for an allow and a decline of both
/// agents. A reading from before the dispatch counts as no time passed and changes nothing.
#[test]
fn the_deadline_is_300_seconds_after_the_dispatch_by_the_readings_alone() {
    assert_eq!(ANSWER_DEADLINE, Duration::from_secs(300), "the deadline");
    let clock = ManualClock::new();
    let early = clock.now();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let at_11 = tick(&clock, 11);
        let at_299 = tick(&clock, 288);
        let at_300 = tick(&clock, 1);
        let at_3600 = tick(&clock, 3_300);

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        assert_eq!(
            receipt.clock_reached(at_300),
            Some(Unknown),
            "{who}: 300 seconds after the dispatch"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after 300 seconds");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.clock_reached(early),
            None,
            "{who}: a reading from before the dispatch"
        );
        assert_eq!(
            receipt.state(),
            Dispatching,
            "{who}: the state after a reading from before the dispatch"
        );
        assert_eq!(
            receipt.clock_reached(at_11),
            None,
            "{who}: eleven seconds after the dispatch"
        );
        assert_eq!(
            receipt.state(),
            Dispatching,
            "{who}: the state after eleven seconds after the dispatch"
        );
        assert_eq!(
            receipt.clock_reached(at_299),
            None,
            "{who}: 299 seconds after the dispatch"
        );
        assert_eq!(receipt.state(), Dispatching, "{who}: after 299 seconds");
        assert_eq!(
            receipt.clock_reached(at_300),
            Some(Unknown),
            "{who}: 300 seconds after the dispatch, after the others"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after 300 seconds, again");
        assert_eq!(
            receipt.clock_reached(at_3600),
            None,
            "{who}: 3,600 seconds after the dispatch"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after 3,600 seconds");
    }
}

/// An update that shows an allow's call ran moves `unknown` to `applied` after the deadline or
/// after a reply that was no evidence. It does not after a failed update, a cancelled update or
/// the agent's end, and nothing else moves `unknown`: not a decline's update, a request, a reply,
/// the end or the clock. Every change is a move the receipt's states permit.
#[test]
fn a_late_update_moves_unknown_to_applied_for_an_allow_and_nothing_else_moves_unknown() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        let deadline = tick(&clock, 300);
        let before = receipt.state();
        assert_eq!(
            receipt.clock_reached(deadline),
            Some(Unknown),
            "{who}: the deadline"
        );
        assert!(
            before.can_transition_to(Unknown),
            "{who}: the deadline's move from {before:?}"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the deadline"
        );
        let late = tick(&clock, 1);
        assert_eq!(receipt.next_request(late), None, "{who}: a request");
        assert_eq!(receipt.state(), Unknown, "{who}: the state after a request");
        assert_eq!(receipt.prompt_replied(late), None, "{who}: a reply");
        assert_eq!(receipt.state(), Unknown, "{who}: the state after a reply");
        assert_eq!(receipt.agent_ended(), None, "{who}: the end");
        assert_eq!(receipt.state(), Unknown, "{who}: the state after the end");
        assert_eq!(receipt.clock_reached(late), None, "{who}: the clock");
        assert_eq!(receipt.state(), Unknown, "{who}: after the events");

        if decision == Decision::Accept {
            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
            let before = receipt.state();
            assert_eq!(
                receipt.clock_reached(deadline),
                Some(Unknown),
                "{who}: the deadline, a second time"
            );
            assert!(
                before.can_transition_to(Unknown),
                "{who}: the deadline's move from {before:?}"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after the deadline, a second time"
            );
            assert_eq!(
                receipt.call_updated(Failed, late),
                None,
                "{who}: a failed update"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after a failed update"
            );
            assert_eq!(
                receipt.call_updated(Cancelled, late),
                None,
                "{who}: a cancelled update"
            );
            assert_eq!(receipt.state(), Unknown, "{who}: after the two updates");

            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a third new receipt");
            let before = receipt.state();
            assert_eq!(
                receipt.clock_reached(deadline),
                Some(Unknown),
                "{who}: the deadline, a third time"
            );
            assert!(
                before.can_transition_to(Unknown),
                "{who}: the deadline's move from {before:?}"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after the deadline, a third time"
            );
            let before = receipt.state();
            assert_eq!(
                receipt.call_updated(InProgress, late),
                Some(Applied),
                "{who}: a late in-progress update"
            );
            assert!(
                before.can_transition_to(Applied),
                "{who}: the late update's move from {before:?}"
            );
            assert_eq!(
                receipt.state(),
                Applied,
                "{who}: the state after a late in-progress update"
            );

            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a fourth new receipt");
            let before = receipt.state();
            assert_eq!(
                receipt.clock_reached(deadline),
                Some(Unknown),
                "{who}: the deadline, a fourth time"
            );
            assert!(
                before.can_transition_to(Unknown),
                "{who}: the deadline's move from {before:?}"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after the deadline, a fourth time"
            );
            let before = receipt.state();
            assert_eq!(
                receipt.call_updated(Completed, late),
                Some(Applied),
                "{who}: a late completed update"
            );
            assert!(
                before.can_transition_to(Applied),
                "{who}: the late completed update's move from {before:?}"
            );
            assert_eq!(
                receipt.state(),
                Applied,
                "{who}: the state after a late completed update"
            );
        } else {
            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
            let before = receipt.state();
            assert_eq!(
                receipt.clock_reached(deadline),
                Some(Unknown),
                "{who}: the deadline, a second time"
            );
            assert!(
                before.can_transition_to(Unknown),
                "{who}: the deadline's move from {before:?}"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after the deadline, a second time"
            );
            assert_eq!(
                receipt.call_updated(InProgress, late),
                None,
                "{who}: a late in-progress update"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after a late in-progress update"
            );
            assert_eq!(
                receipt.call_updated(Completed, late),
                None,
                "{who}: a late completed update"
            );
            assert_eq!(receipt.state(), Unknown, "{who}: after the two updates");
        }
    }

    let start = clock.now();
    let mut receipt = AnswerReceipt::new(AcpDialect::Qoder, Decision::Accept, start);
    assert_eq!(receipt.state(), Dispatching, "Qoder Accept: a new receipt");
    let now = tick(&clock, 1);
    let before = receipt.state();
    assert_eq!(
        receipt.prompt_replied(now),
        Some(Unknown),
        "Qoder Accept: the reply"
    );
    assert!(
        before.can_transition_to(Unknown),
        "Qoder Accept: the reply's move from {before:?}"
    );
    assert_eq!(
        receipt.state(),
        Unknown,
        "Qoder Accept: the state after the reply"
    );
    let before = receipt.state();
    assert_eq!(
        receipt.call_updated(Completed, now),
        Some(Applied),
        "Qoder Accept: a completed update after the reply"
    );
    assert!(
        before.can_transition_to(Applied),
        "Qoder Accept: the late update's move from {before:?}"
    );
    assert_eq!(
        receipt.state(),
        Applied,
        "Qoder Accept: the state after a completed update after the reply"
    );
}

/// An answer that was confirmed stays applied whatever follows, for an allow of each agent and for
/// a Gemini decline that the next request confirmed: no update, request, reply, end or reading of
/// the clock changes it, and a cancel sent afterwards leaves it as it is.
#[test]
fn a_confirmed_answer_stays_applied_whatever_follows() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS.into_iter().filter(|(dialect, decision)| {
        *decision == Decision::Accept || *dialect == AcpDialect::Gemini
    }) {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        let now = tick(&clock, 1);
        let before = receipt.state();
        let confirmed = if decision == Decision::Accept {
            receipt.call_updated(InProgress, now)
        } else {
            receipt.next_request(now)
        };
        assert_eq!(confirmed, Some(Applied), "{who}: the confirmation");
        assert!(
            before.can_transition_to(Applied),
            "{who}: the confirmation's move from {before:?}"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after the confirmation"
        );

        assert_eq!(
            receipt.call_updated(InProgress, now),
            None,
            "{who}: an in-progress update"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after an in-progress update"
        );
        assert_eq!(
            receipt.call_updated(Completed, now),
            None,
            "{who}: a completed update"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after a completed update"
        );
        assert_eq!(
            receipt.call_updated(Failed, now),
            None,
            "{who}: a failed update"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after a failed update"
        );
        assert_eq!(
            receipt.call_updated(Cancelled, now),
            None,
            "{who}: a cancelled update"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after a cancelled update"
        );
        assert_eq!(receipt.next_request(now), None, "{who}: a request");
        assert_eq!(receipt.state(), Applied, "{who}: the state after a request");
        assert_eq!(receipt.prompt_replied(now), None, "{who}: a reply");
        assert_eq!(receipt.state(), Applied, "{who}: the state after a reply");
        assert_eq!(receipt.agent_ended(), None, "{who}: the end");
        assert_eq!(receipt.state(), Applied, "{who}: after the events");
        let later = tick(&clock, 3_600);
        assert_eq!(receipt.clock_reached(later), None, "{who}: the clock");
        assert_eq!(receipt.state(), Applied, "{who}: after the clock");
        receipt.cancel_sent();
        assert_eq!(receipt.state(), Applied, "{who}: after a cancel");
    }
}

/// The deadline is judged before the event that comes after it, with no reading of the clock
/// between: Gemini's reply at 299 seconds is evidence, its reply or request at 300 seconds is
/// not, and an update at 300 seconds finds the answer already `unknown`, so a decline reads
/// `unknown` and an allow is applied.
#[test]
fn the_deadline_is_applied_before_the_event_that_comes_after_it() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let before_deadline = tick(&clock, 299);
        let at_deadline = tick(&clock, 1);
        if dialect == AcpDialect::Gemini {
            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
            assert_eq!(
                receipt.prompt_replied(before_deadline),
                Some(Applied),
                "{who}: a reply at 299 seconds"
            );
            assert_eq!(
                receipt.state(),
                Applied,
                "{who}: the state after a reply at 299 seconds"
            );

            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
            assert_eq!(
                receipt.prompt_replied(at_deadline),
                Some(Unknown),
                "{who}: a reply at 300 seconds"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after a reply at 300 seconds"
            );

            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a third new receipt");
            assert_eq!(
                receipt.next_request(at_deadline),
                Some(Unknown),
                "{who}: a request at 300 seconds"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: the state after a request at 300 seconds"
            );
        }

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a later new receipt");
        let expected = if decision == Decision::Accept {
            Applied
        } else {
            Unknown
        };
        assert_eq!(
            receipt.call_updated(InProgress, at_deadline),
            Some(expected),
            "{who}: an in-progress update at 300 seconds"
        );
        assert_eq!(receipt.state(), expected, "{who}: after the update");
    }
}

/// A first reading long after the dispatch finds the answer `unknown`, whatever the number of
/// seconds is and for an allow and a decline of both agents; an update of a decline read that
/// late leaves it `unknown` too.
#[test]
fn a_first_reading_long_after_the_dispatch_reads_unknown() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let at_301 = tick(&clock, 301);
        let at_3600 = tick(&clock, 3_299);

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        assert_eq!(
            receipt.clock_reached(at_301),
            Some(Unknown),
            "{who}: a first reading at 301 seconds"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after 301 seconds");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.clock_reached(at_3600),
            Some(Unknown),
            "{who}: a first reading at 3,600 seconds"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after 3,600 seconds");

        if decision == Decision::Decline {
            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a third new receipt");
            assert_eq!(
                receipt.call_updated(InProgress, at_3600),
                Some(Unknown),
                "{who}: an in-progress update first read at 3,600 seconds"
            );
            assert_eq!(receipt.state(), Unknown, "{who}: after the update");
        }
    }
}

/// An allow whose first reading after the deadline is its call's update, with no reading of the
/// clock before it, reads `applied` and the call says so, with no `unknown` before it: a call
/// returns only the state the receipt ends in.
#[test]
fn an_allow_updated_after_the_deadline_with_no_clock_reading_before_it_reads_applied() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(_, decision)| *decision == Decision::Accept)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let late = tick(&clock, 301);

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        assert_eq!(
            receipt.call_updated(InProgress, late),
            Some(Applied),
            "{who}: an in-progress update at 301 seconds"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: after the in-progress update"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.call_updated(Completed, late),
            Some(Applied),
            "{who}: a completed update at 301 seconds"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: after the completed update"
        );
    }
}

/// An allow that reads `unknown` is applied by either update on each route that leaves the way
/// open: the deadline, with a cancel sent while it reads `unknown` or not; the reply of Qoder; the
/// reply of Gemini after a cancel.
#[test]
fn an_allow_that_reads_unknown_is_applied_by_either_update_on_each_open_route() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(_, decision)| *decision == Decision::Accept)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let now = tick(&clock, 1);
        let deadline = tick(&clock, 299);

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        assert_eq!(
            receipt.clock_reached(deadline),
            Some(Unknown),
            "{who}: the deadline"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the deadline"
        );
        assert_eq!(
            receipt.call_updated(InProgress, deadline),
            Some(Applied),
            "{who}: an in-progress update after the deadline"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after an in-progress update after the deadline"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.clock_reached(deadline),
            Some(Unknown),
            "{who}: the deadline, a second time"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the deadline, a second time"
        );
        assert_eq!(
            receipt.call_updated(Completed, deadline),
            Some(Applied),
            "{who}: a completed update after the deadline"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after a completed update after the deadline"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a third new receipt");
        assert_eq!(
            receipt.clock_reached(deadline),
            Some(Unknown),
            "{who}: the deadline, a third time"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the deadline, a third time"
        );
        receipt.cancel_sent();
        assert_eq!(receipt.state(), Unknown, "{who}: a cancel while unknown");
        assert_eq!(
            receipt.call_updated(Completed, deadline),
            Some(Applied),
            "{who}: a completed update after a cancel that came while unknown"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after a completed update after a cancel that came while unknown"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a fourth new receipt");
        receipt.cancel_sent();
        assert_eq!(
            receipt.prompt_replied(now),
            Some(Unknown),
            "{who}: the reply after a cancel"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the reply after a cancel"
        );
        assert_eq!(
            receipt.call_updated(Completed, now),
            Some(Applied),
            "{who}: a completed update after the reply"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after a completed update after the reply"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a fifth new receipt");
        receipt.cancel_sent();
        assert_eq!(
            receipt.prompt_replied(now),
            Some(Unknown),
            "{who}: the reply after a cancel, a second time"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the reply after a cancel, a second time"
        );
        assert_eq!(
            receipt.call_updated(InProgress, now),
            Some(Applied),
            "{who}: an in-progress update after the reply"
        );
        assert_eq!(
            receipt.state(),
            Applied,
            "{who}: the state after an in-progress update after the reply"
        );
    }

    let start = clock.now();
    let now = tick(&clock, 1);
    let mut receipt = AnswerReceipt::new(AcpDialect::Qoder, Decision::Accept, start);
    assert_eq!(receipt.state(), Dispatching, "Qoder Accept: a new receipt");
    assert_eq!(
        receipt.prompt_replied(now),
        Some(Unknown),
        "Qoder Accept: the reply"
    );
    assert_eq!(
        receipt.state(),
        Unknown,
        "Qoder Accept: the state after the reply"
    );
    assert_eq!(
        receipt.call_updated(InProgress, now),
        Some(Applied),
        "Qoder Accept: an in-progress update after the reply"
    );
    assert_eq!(
        receipt.state(),
        Applied,
        "Qoder Accept: the state after an in-progress update after the reply"
    );

    let mut receipt = AnswerReceipt::new(AcpDialect::Qoder, Decision::Accept, start);
    assert_eq!(
        receipt.state(),
        Dispatching,
        "Qoder Accept: a second new receipt"
    );
    assert_eq!(
        receipt.prompt_replied(now),
        Some(Unknown),
        "Qoder Accept: the reply, a second time"
    );
    assert_eq!(
        receipt.state(),
        Unknown,
        "Qoder Accept: the state after the reply, a second time"
    );
    assert_eq!(
        receipt.call_updated(Completed, now),
        Some(Applied),
        "Qoder Accept: a completed update after the reply"
    );
    assert_eq!(
        receipt.state(),
        Applied,
        "Qoder Accept: the state after a completed update after the reply"
    );
}

/// A terminal result of the call and the agent's end close the receipt to a later update: after a
/// failed or cancelled update, or after the end, an update that shows the call ran changes
/// nothing and the receipt stays `unknown`, before the deadline and across it.
#[test]
fn a_terminal_result_or_the_end_closes_the_receipt_to_a_later_update() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS
        .into_iter()
        .filter(|(_, decision)| *decision == Decision::Accept)
    {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let now = tick(&clock, 1);
        let deadline = tick(&clock, 299);

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        assert_eq!(
            receipt.call_updated(Failed, now),
            Some(Unknown),
            "{who}: a failed update"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after a failed update"
        );
        assert_eq!(
            receipt.call_updated(InProgress, now),
            None,
            "{who}: an in-progress update after the failed one"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after an in-progress update after the failed one"
        );
        assert_eq!(
            receipt.call_updated(Completed, now),
            None,
            "{who}: a completed update after the failed one"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after the failed update");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        assert_eq!(
            receipt.call_updated(Cancelled, now),
            Some(Unknown),
            "{who}: a cancelled update"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after a cancelled update"
        );
        assert_eq!(
            receipt.call_updated(InProgress, now),
            None,
            "{who}: an in-progress update after the cancelled one"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after an in-progress update after the cancelled one"
        );
        assert_eq!(
            receipt.call_updated(Completed, now),
            None,
            "{who}: a completed update after the cancelled one"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: after the cancelled update"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a third new receipt");
        assert_eq!(receipt.agent_ended(), Some(Unknown), "{who}: the end");
        assert_eq!(receipt.state(), Unknown, "{who}: the state after the end");
        assert_eq!(
            receipt.call_updated(InProgress, now),
            None,
            "{who}: an in-progress update after the end"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after an in-progress update after the end"
        );
        assert_eq!(
            receipt.call_updated(Completed, now),
            None,
            "{who}: a completed update after the end"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after the end");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a fourth new receipt");
        assert_eq!(
            receipt.clock_reached(deadline),
            Some(Unknown),
            "{who}: the deadline"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the deadline"
        );
        assert_eq!(
            receipt.agent_ended(),
            None,
            "{who}: the end after the deadline"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the end after the deadline"
        );
        assert_eq!(
            receipt.call_updated(Completed, deadline),
            None,
            "{who}: a completed update after the deadline and the end"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: after the deadline and the end"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a fifth new receipt");
        assert_eq!(
            receipt.clock_reached(deadline),
            Some(Unknown),
            "{who}: the deadline, a second time"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the deadline, a second time"
        );
        assert_eq!(
            receipt.call_updated(Failed, deadline),
            None,
            "{who}: a failed update after the deadline"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after a failed update after the deadline"
        );
        assert_eq!(
            receipt.call_updated(Completed, deadline),
            None,
            "{who}: a completed update after the deadline and the failed one"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: after the deadline and the failed update"
        );
    }
}

/// A cancel changes no state by itself, and sending it twice is as sending it once. Only Gemini's
/// next request and reply notice it, and Qoder's do not. After a cancel a failed or cancelled
/// update, and each update of a decline, give what they give with no cancel.
#[test]
fn a_cancel_changes_no_state_and_only_geminis_next_request_and_reply_notice_it() {
    let clock = ManualClock::new();
    clock.advance(Duration::from_secs(1_000));
    for (dialect, decision) in COMBINATIONS {
        let who = format!("{dialect:?} {decision:?}");
        let start = clock.now();
        let now = tick(&clock, 1);

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a new receipt");
        receipt.cancel_sent();
        assert_eq!(
            receipt.call_updated(Failed, now),
            Some(Unknown),
            "{who}: a failed update after a cancel"
        );
        assert_eq!(receipt.state(), Unknown, "{who}: after the failed update");

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a second new receipt");
        receipt.cancel_sent();
        assert_eq!(
            receipt.call_updated(Cancelled, now),
            Some(Unknown),
            "{who}: a cancelled update after a cancel"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: after the cancelled update"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a third new receipt");
        receipt.cancel_sent();
        receipt.cancel_sent();
        assert_eq!(receipt.state(), Dispatching, "{who}: after two cancels");
        assert_eq!(
            receipt.prompt_replied(now),
            Some(Unknown),
            "{who}: the reply after two cancels"
        );
        assert_eq!(
            receipt.state(),
            Unknown,
            "{who}: the state after the reply after two cancels"
        );

        let mut receipt = AnswerReceipt::new(dialect, decision, start);
        assert_eq!(receipt.state(), Dispatching, "{who}: a fourth new receipt");
        receipt.cancel_sent();
        receipt.cancel_sent();
        assert_eq!(
            receipt.next_request(now),
            None,
            "{who}: the next request after two cancels"
        );
        assert_eq!(
            receipt.state(),
            Dispatching,
            "{who}: after the next request"
        );

        if decision == Decision::Decline {
            let mut receipt = AnswerReceipt::new(dialect, decision, start);
            assert_eq!(receipt.state(), Dispatching, "{who}: a fifth new receipt");
            receipt.cancel_sent();
            assert_eq!(
                receipt.call_updated(InProgress, now),
                None,
                "{who}: an in-progress update after a cancel"
            );
            assert_eq!(
                receipt.state(),
                Dispatching,
                "{who}: after the in-progress update"
            );
            assert_eq!(
                receipt.call_updated(Completed, now),
                Some(Unknown),
                "{who}: a completed update after a cancel"
            );
            assert_eq!(
                receipt.state(),
                Unknown,
                "{who}: after the completed update"
            );
        }
    }
}
