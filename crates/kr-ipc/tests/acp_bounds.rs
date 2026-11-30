//! The waits of the launcher and the worker, and the relations between them.
//!
//! A side that waits for the other's work has to wait longer than that work can take. The values
//! are choices, and the relations are what the design rests on: a value changed alone breaks one
//! of them or the table.

use std::time::Duration;

use kr_ipc::acp_bounds::Bounds;

const fn secs(count: u64) -> Duration {
    Duration::from_secs(count)
}

const fn millis(count: u64) -> Duration {
    Duration::from_millis(count)
}

/// KR-REQ-11.26: the default bounds are the table of waits, value for value.
///
/// Red until the bounds hold their values.
#[test]
fn kr_req_11_26_the_default_bounds_are_the_table_of_waits() {
    let expected = Bounds {
        connect_wait: secs(2),
        write_wait: secs(1),
        send_wait: secs(1),
        tick: millis(100),
        plan_wait: secs(50),
        report_deadline: secs(6),
        go_wait: secs(5),
        exec_wait: secs(5),
        request_wait: secs(15),
        orphan_wait: secs(20),
        short_collect: secs(2),
        gate_life: secs(20),
        hello_deadline: secs(5),
        verify_deadline: secs(10),
        copy_deadline: secs(25),
        admit_phase: secs(40),
        report_frame_wait: secs(8),
        go_deadline: secs(3),
        executed_wait: secs(8),
        image_phase: secs(12),
        hand_over_wait: secs(5),
        helper_room: 3,
        start_lock_wait: secs(10),
        session_budget: secs(3),
        collect_wait: secs(5),
        cleanup_wait: secs(1),
        ending_bound: secs(16),
    };
    assert_eq!(Bounds::DEFAULT, expected);
}

/// KR-REQ-11.26: every wait is longer than the work it waits for.
///
/// The relations are the design's: the descriptor message's wait is longer than its send, the
/// launcher's wait for the plan covers the worker's whole admission, a gated child outlives the
/// launcher's report and the worker's go, and so on down the table. The cases' own waits are
/// stated here, since the relations between them and the product's are part of the same table.
///
/// Red until the bounds hold their values.
#[test]
fn kr_req_11_26_every_wait_is_longer_than_the_work_it_waits_for() {
    let bounds = Bounds::DEFAULT;
    // The cases' own waits.
    let case_wait = secs(30);
    let guard_wait = secs(5);
    let standin_life = secs(60);
    let gate_end_wait = secs(3);
    let eof_wait = secs(3);
    // The ladder's own timers, and the bound of the closure the ending has to fit in.
    let ladder_timers = secs(13);
    let closure_bound = secs(17);

    assert!(
        bounds.hand_over_wait > bounds.send_wait + bounds.tick,
        "the hand-over's wait covers the launcher's send and a tick"
    );
    assert!(
        bounds.plan_wait >= bounds.hello_deadline + bounds.admit_phase + secs(5),
        "the plan's wait covers the hello's read and the whole admission"
    );
    assert!(
        bounds.go_wait > bounds.go_deadline,
        "the launcher's wait for the go is longer than the worker's go"
    );
    assert!(
        bounds.request_wait > bounds.image_phase,
        "the launcher's wait for the request covers the worker's image check"
    );
    assert!(
        bounds.orphan_wait > bounds.ending_bound,
        "the launcher outlives the worker's ending of the agent"
    );
    assert!(
        bounds.gate_life > bounds.report_deadline + bounds.write_wait + bounds.go_wait,
        "the gated child outlives the report and the go"
    );
    assert!(
        bounds.admit_phase
            >= bounds.verify_deadline + bounds.copy_deadline + bounds.write_wait + secs(4),
        "the admission covers the check, the copy and a write"
    );
    assert!(
        bounds.report_frame_wait > bounds.report_deadline + secs(1),
        "the worker's wait for the report covers the launcher's report and the plan's delivery"
    );
    assert!(
        bounds.executed_wait > bounds.exec_wait + bounds.write_wait,
        "the worker's wait for the start covers the launcher's wait and a write"
    );
    assert_eq!(
        bounds.image_phase,
        bounds.verify_deadline + bounds.write_wait + secs(1),
        "the image phase is the check, a write and a second"
    );
    assert_eq!(
        bounds.ending_bound,
        ladder_timers + bounds.session_budget,
        "the ending's bound is the ladder's timers and the session's budget"
    );
    assert!(
        bounds.ending_bound < closure_bound,
        "the ending fits in the closure"
    );
    assert!(
        standin_life > case_wait + guard_wait,
        "a stand-in program outlives a case and its guard"
    );
    assert!(
        gate_end_wait < bounds.gate_life,
        "a case waits for the gated child's end for less than its life"
    );
    assert!(
        eof_wait < bounds.orphan_wait,
        "a case waits for the launcher's end for less than the orphan wait"
    );
}
