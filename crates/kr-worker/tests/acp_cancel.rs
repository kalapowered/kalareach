//! The window after a cancel, on the clock's readings and the events an agent's dialect names: until
//! when an approval request that follows a cancel is answered `cancelled`, and what ends that.
//! Each case makes its own window and its own manual clock, and reads the clock only to name an
//! instant to ask about.

use std::time::Duration;

use kr_plugin_sdk::acp::AcpDialect;
use kr_transport::clock::{ContinuousClock, ContinuousInstant, ManualClock};
use kr_worker::acp::cancel::{CancelWindow, QODER_WINDOW};

/// Moves `clock` forward to `seconds` after `start` and returns that reading. A case asks for
/// readings in order and never for one before the clock's own. It computes a reading and asserts
/// nothing.
fn at(clock: &ManualClock, start: ContinuousInstant, seconds: u64) -> ContinuousInstant {
    let target = Duration::from_secs(seconds);
    clock.advance(target.saturating_sub(clock.now().saturating_duration_since(start)));
    clock.now()
}

/// A Qoder window is open for thirty seconds after the cancel, whether or not a prompt was in
/// flight, and closed from the thirtieth second on. Nothing but time ends it here: no other cancel,
/// no dispatch and no end of the agent comes, and a quiet period of ten seconds closes nothing.
#[test]
fn a_qoder_window_is_open_for_thirty_seconds_after_the_cancel_and_closed_from_then_on() {
    assert_eq!(QODER_WINDOW, Duration::from_secs(30));
    for prompt_in_flight in [false, true] {
        let clock = ManualClock::new();
        let start = clock.now();
        let mut window = CancelWindow::new(AcpDialect::Qoder);
        assert!(
            !window.is_open(start),
            "{prompt_in_flight}: none before a cancel"
        );
        window.open(start, prompt_in_flight);
        assert!(
            window.is_open(start),
            "{prompt_in_flight}: open at the cancel"
        );
        assert!(
            window.is_open(at(&clock, start, 1)),
            "{prompt_in_flight}: open at 1"
        );
        assert!(
            window.is_open(at(&clock, start, 11)),
            "{prompt_in_flight}: a quiet period of ten seconds closes nothing"
        );
        assert!(
            window.is_open(at(&clock, start, 29)),
            "{prompt_in_flight}: open at 29"
        );
        assert!(
            !window.is_open(at(&clock, start, 30)),
            "{prompt_in_flight}: closed at 30"
        );
        assert!(
            !window.is_open(at(&clock, start, 31)),
            "{prompt_in_flight}: closed at 31"
        );
        assert!(
            !window.is_open(at(&clock, start, 3600)),
            "{prompt_in_flight}: closed at 3600"
        );
    }
}

/// A Gemini window has no time limit and closes at the reply to the cancelled prompt; the dispatch
/// of a prompt does not close it.
#[test]
fn a_gemini_window_has_no_time_limit_and_closes_at_the_reply_to_the_cancelled_prompt() {
    let clock = ManualClock::new();
    let start = clock.now();
    let mut window = CancelWindow::new(AcpDialect::Gemini);
    window.open(start, true);
    assert!(window.is_open(at(&clock, start, 1)), "open at 1");
    assert!(window.is_open(at(&clock, start, 31)), "open at 31");
    assert!(window.is_open(at(&clock, start, 3600)), "open at 3600");
    window.prompt_dispatched();
    assert!(
        window.is_open(at(&clock, start, 3600)),
        "a dispatch leaves a Gemini window open"
    );
    window.prompt_replied();
    assert!(
        !window.is_open(at(&clock, start, 3600)),
        "the reply closes a Gemini window"
    );
}

/// The reply to our own prompt does not close a Qoder window: Qoder answers a prompt that waits
/// behind a turn of its own `cancelled` at once, so the reply proves no end. The clock still ends
/// the window.
#[test]
fn the_reply_to_our_own_prompt_does_not_close_a_qoder_window() {
    let clock = ManualClock::new();
    let start = clock.now();
    let mut window = CancelWindow::new(AcpDialect::Qoder);
    window.open(start, true);
    assert!(
        window.is_open(at(&clock, start, 2)),
        "open before the reply"
    );
    window.prompt_replied();
    assert!(
        window.is_open(at(&clock, start, 3)),
        "open at 3, after the reply"
    );
    assert!(
        window.is_open(at(&clock, start, 29)),
        "open at 29, after the reply"
    );
    assert!(
        !window.is_open(at(&clock, start, 30)),
        "the clock still ends the window"
    );
}

/// The dispatch of our next prompt closes a Qoder window, whether or not a prompt was in flight at
/// the cancel, so an approval for the new prompt shows. With a prompt in flight its reply comes
/// first, as the worker sends one prompt at a time.
#[test]
fn the_dispatch_of_our_next_prompt_closes_a_qoder_window() {
    for prompt_in_flight in [false, true] {
        let clock = ManualClock::new();
        let start = clock.now();
        let mut window = CancelWindow::new(AcpDialect::Qoder);
        window.open(start, prompt_in_flight);
        assert!(
            window.is_open(at(&clock, start, 4)),
            "{prompt_in_flight}: open before the dispatch"
        );
        if prompt_in_flight {
            window.prompt_replied();
            assert!(
                window.is_open(at(&clock, start, 4)),
                "{prompt_in_flight}: still open after the reply"
            );
        }
        window.prompt_dispatched();
        assert!(
            !window.is_open(at(&clock, start, 5)),
            "{prompt_in_flight}: closed at 5"
        );
        assert!(
            !window.is_open(at(&clock, start, 6)),
            "{prompt_in_flight}: closed at 6"
        );
        assert!(
            !window.is_open(at(&clock, start, 29)),
            "{prompt_in_flight}: closed at 29"
        );
    }
}

/// The agent's end closes a window of either dialect.
#[test]
fn the_agents_end_closes_a_window_of_either_dialect() {
    for dialect in [AcpDialect::Gemini, AcpDialect::Qoder] {
        let clock = ManualClock::new();
        let start = clock.now();
        let mut window = CancelWindow::new(dialect);
        window.open(start, true);
        assert!(
            window.is_open(at(&clock, start, 1)),
            "{dialect:?}: open before the end"
        );
        window.agent_ended();
        assert!(
            !window.is_open(at(&clock, start, 1)),
            "{dialect:?}: closed at 1"
        );
        assert!(
            !window.is_open(at(&clock, start, 2)),
            "{dialect:?}: closed at 2"
        );
    }
}

/// A cancel with no prompt in flight opens a Qoder window, which can belong to a turn of the agent's
/// own, and opens no Gemini window, which has no turn without a prompt of ours.
#[test]
fn a_cancel_with_no_prompt_in_flight_opens_a_qoder_window_and_no_gemini_window() {
    let clock = ManualClock::new();
    let start = clock.now();
    let mut qoder = CancelWindow::new(AcpDialect::Qoder);
    qoder.open(start, false);
    assert!(qoder.is_open(start), "a Qoder window is open at the cancel");
    assert!(
        qoder.is_open(at(&clock, start, 1)),
        "a Qoder window is open at 1"
    );
    let mut gemini = CancelWindow::new(AcpDialect::Gemini);
    gemini.open(start, false);
    assert!(!gemini.is_open(start), "no Gemini window at the cancel");
    assert!(
        !gemini.is_open(at(&clock, start, 1)),
        "no Gemini window at 1"
    );
}

/// A later cancel opens a new window after one closed, by a dispatch, by time or by a reply, and
/// measures it from its own reading. Each part begins with its first window open, and keeps the
/// worker's order: a prompt that was dispatched is answered before the next cancel when the next
/// cancel has no prompt in flight. The last part is a Qoder agent that ran two turns of its own, so
/// no prompt of ours and no other event comes between its two cancels.
#[test]
fn a_later_cancel_opens_a_new_window_after_one_closed() {
    // A Qoder window that a dispatch closed.
    let clock = ManualClock::new();
    let start = clock.now();
    let mut window = CancelWindow::new(AcpDialect::Qoder);
    window.open(start, true);
    assert!(
        window.is_open(at(&clock, start, 1)),
        "the first window is open"
    );
    window.prompt_replied();
    window.prompt_dispatched();
    assert!(
        !window.is_open(at(&clock, start, 5)),
        "the first window closed"
    );
    window.prompt_replied();
    window.open(at(&clock, start, 40), false);
    assert!(
        window.is_open(at(&clock, start, 40)),
        "open at the second cancel"
    );
    assert!(window.is_open(at(&clock, start, 69)), "open at 69");
    assert!(!window.is_open(at(&clock, start, 70)), "closed at 70");

    // A Qoder window that time closed.
    let clock = ManualClock::new();
    let start = clock.now();
    let mut window = CancelWindow::new(AcpDialect::Qoder);
    window.open(start, false);
    assert!(
        window.is_open(at(&clock, start, 1)),
        "the first window is open"
    );
    assert!(
        !window.is_open(at(&clock, start, 31)),
        "the first window closed by time"
    );
    window.prompt_dispatched();
    window.prompt_replied();
    window.open(at(&clock, start, 40), false);
    assert!(
        window.is_open(at(&clock, start, 40)),
        "open at the second cancel"
    );
    assert!(
        window.is_open(at(&clock, start, 69)),
        "open at 69 after a window that timed out"
    );
    assert!(
        !window.is_open(at(&clock, start, 70)),
        "closed at 70 after a window that timed out"
    );

    // A Gemini window that the reply closed.
    let clock = ManualClock::new();
    let start = clock.now();
    let mut window = CancelWindow::new(AcpDialect::Gemini);
    window.open(start, true);
    assert!(
        window.is_open(at(&clock, start, 1)),
        "the first Gemini window is open"
    );
    window.prompt_replied();
    assert!(
        !window.is_open(at(&clock, start, 5)),
        "the first Gemini window closed"
    );
    window.prompt_dispatched();
    window.open(at(&clock, start, 10), true);
    assert!(
        window.is_open(at(&clock, start, 100)),
        "a new Gemini window is open at 100"
    );
    window.prompt_replied();
    assert!(
        !window.is_open(at(&clock, start, 100)),
        "the reply closes the new Gemini window"
    );

    // A Qoder window that time closed, with no event between the two cancels.
    let clock = ManualClock::new();
    let start = clock.now();
    let mut window = CancelWindow::new(AcpDialect::Qoder);
    window.open(start, false);
    assert!(
        window.is_open(at(&clock, start, 1)),
        "the first window is open before time closes it"
    );
    assert!(
        !window.is_open(at(&clock, start, 31)),
        "the first window closed by time"
    );
    window.open(at(&clock, start, 40), false);
    assert!(
        window.is_open(at(&clock, start, 40)),
        "open at the second cancel with no event between the cancels"
    );
    assert!(
        window.is_open(at(&clock, start, 69)),
        "open at 69 with no event between the cancels"
    );
    assert!(
        !window.is_open(at(&clock, start, 70)),
        "closed at 70 with no event between the cancels"
    );
}

/// A second cancel inside an open Qoder window restarts its thirty seconds, and one reply closes a
/// Gemini window however many cancels preceded it.
#[test]
fn a_second_cancel_restarts_a_qoder_window_and_one_reply_closes_a_gemini_window_after_two() {
    let clock = ManualClock::new();
    let start = clock.now();
    let mut qoder = CancelWindow::new(AcpDialect::Qoder);
    qoder.open(start, true);
    assert!(
        qoder.is_open(at(&clock, start, 19)),
        "the first window is open before the second cancel"
    );
    qoder.open(at(&clock, start, 20), true);
    assert!(
        qoder.is_open(at(&clock, start, 49)),
        "open 29 seconds after the second cancel"
    );
    assert!(
        !qoder.is_open(at(&clock, start, 50)),
        "closed 30 seconds after the second cancel"
    );

    let clock = ManualClock::new();
    let start = clock.now();
    let mut gemini = CancelWindow::new(AcpDialect::Gemini);
    gemini.open(start, true);
    assert!(
        gemini.is_open(at(&clock, start, 19)),
        "the first Gemini window is open before the second cancel"
    );
    gemini.open(at(&clock, start, 20), true);
    assert!(
        gemini.is_open(at(&clock, start, 21)),
        "open after two cancels"
    );
    gemini.prompt_replied();
    assert!(
        !gemini.is_open(at(&clock, start, 21)),
        "one reply closes the window"
    );
}

/// A reading before the cancel's counts as no time passed, so the window is open at it, for both
/// dialects. The reading is 40 seconds before the cancel, further back than a Qoder window is long,
/// so a window that took the distance between the two readings would be closed at it.
#[test]
fn a_reading_before_the_cancel_counts_as_no_time_passed() {
    for dialect in [AcpDialect::Gemini, AcpDialect::Qoder] {
        let clock = ManualClock::new();
        let early = clock.now();
        clock.advance(Duration::from_secs(40));
        let cancelled = clock.now();
        let mut window = CancelWindow::new(dialect);
        window.open(cancelled, true);
        assert!(window.is_open(cancelled), "{dialect:?}: open at the cancel");
        assert!(
            window.is_open(early),
            "{dialect:?}: open at a reading before the cancel"
        );
    }
}

/// A cancel that carries an older reading than the open window's does not shorten a Qoder window:
/// the window runs thirty seconds from the later reading.
#[test]
fn a_cancel_with_an_older_reading_does_not_shorten_an_open_qoder_window() {
    let clock = ManualClock::new();
    let start = clock.now();
    let later = at(&clock, start, 20);
    let mut window = CancelWindow::new(AcpDialect::Qoder);
    window.open(later, true);
    assert!(
        window.is_open(at(&clock, start, 21)),
        "the window is open before the older cancel"
    );
    window.open(start, true);
    assert!(
        window.is_open(at(&clock, start, 49)),
        "open 29 seconds after the later reading"
    );
    assert!(
        !window.is_open(at(&clock, start, 50)),
        "closed 30 seconds after the later reading"
    );
}

/// A cancel with no prompt in flight leaves an open Gemini window open: a cancel never closes a
/// window.
#[test]
fn a_cancel_with_no_prompt_in_flight_leaves_an_open_gemini_window_open() {
    let clock = ManualClock::new();
    let start = clock.now();
    let mut window = CancelWindow::new(AcpDialect::Gemini);
    window.open(start, true);
    assert!(
        window.is_open(at(&clock, start, 1)),
        "the window is open before the second cancel"
    );
    window.open(at(&clock, start, 1), false);
    assert!(
        window.is_open(at(&clock, start, 2)),
        "a cancel with no prompt in flight leaves the window open"
    );
    window.prompt_replied();
    assert!(!window.is_open(at(&clock, start, 2)), "the reply closes it");
}

/// A dispatch and a reply that come before any cancel leave no trace: the window a later cancel
/// opens is the same as on a new value.
#[test]
fn a_dispatch_and_a_reply_before_a_cancel_leave_no_trace_in_the_window_it_opens() {
    for dialect in [AcpDialect::Gemini, AcpDialect::Qoder] {
        let clock = ManualClock::new();
        let start = clock.now();
        let mut window = CancelWindow::new(dialect);
        window.prompt_dispatched();
        window.prompt_replied();
        assert!(
            !window.is_open(start),
            "{dialect:?}: no window before a cancel"
        );
        window.open(start, true);
        assert!(
            window.is_open(at(&clock, start, 1)),
            "{dialect:?}: open at 1"
        );
        if dialect == AcpDialect::Qoder {
            assert!(
                window.is_open(at(&clock, start, 29)),
                "{dialect:?}: open at 29"
            );
            assert!(
                !window.is_open(at(&clock, start, 30)),
                "{dialect:?}: closed at 30"
            );
        }
    }
}
