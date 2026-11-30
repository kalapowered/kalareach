//! The waits of the two programs that hand an agent's streams from one to the other.
//!
//! The launcher and the worker each wait for the other, and a side that waits for the other's work
//! has to wait longer than the other's work can take, or it gives up on an answer that is on its
//! way. So every bound stands in one struct, in the one crate both programs link, and what ties one
//! bound to another is a relation the cases of this crate check against [`Bounds::DEFAULT`].

use std::time::Duration;

/// Every wait of the launcher, its gated child and the worker, and the count of jobs the worker's
/// helper threads may hold at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    /// How long the launcher waits to connect to the worker.
    pub connect_wait: Duration,
    /// How long one write of the launcher to the worker may take.
    pub write_wait: Duration,
    /// How long the launcher's send of the descriptor message may take.
    pub send_wait: Duration,
    /// How often the launcher looks at its terminal and its connection.
    pub tick: Duration,
    /// How long the launcher waits for the worker's plan, counted from its own hello.
    pub plan_wait: Duration,
    /// The one deadline of the launcher from the arrival of the plan to the end of its report.
    pub report_deadline: Duration,
    /// How long the launcher waits for the worker's go.
    pub go_wait: Duration,
    /// How long the launcher waits for the agent's program to start.
    pub exec_wait: Duration,
    /// How long the launcher waits for the worker's request for the descriptors.
    pub request_wait: Duration,
    /// How long the launcher stays after the worker is gone.
    pub orphan_wait: Duration,
    /// How long the launcher collects a child it has ended.
    pub short_collect: Duration,
    /// How long the gated child waits for its release before it ends on its own.
    pub gate_life: Duration,
    /// How long the worker reads a connection's first frame.
    pub hello_deadline: Duration,
    /// How long the worker's check of an image may take.
    pub verify_deadline: Duration,
    /// How long the worker's copy of an image and its hash passes may take.
    pub copy_deadline: Duration,
    /// The one deadline of the worker's admission of a launcher.
    pub admit_phase: Duration,
    /// How long the worker waits for the launcher's report of the gated child.
    pub report_frame_wait: Duration,
    /// The one deadline of the worker's go, record included.
    pub go_deadline: Duration,
    /// How long the worker waits for the launcher to say the agent's program started.
    pub executed_wait: Duration,
    /// The one deadline of the worker's check of the launcher's image.
    pub image_phase: Duration,
    /// How long the worker waits for the descriptor message.
    pub hand_over_wait: Duration,
    /// How many jobs, in all the helpers of one worker together, may be unfinished.
    pub helper_room: usize,
    /// How long the worker waits for the lock that keeps a start from inheriting a descriptor.
    pub start_lock_wait: Duration,
    /// How long the worker waits for its session's lock in one job.
    pub session_budget: Duration,
    /// How long the worker waits to collect a process it has ended.
    pub collect_wait: Duration,
    /// How long the worker spends closing a connection and its descriptors.
    pub cleanup_wait: Duration,
    /// How long the worker's ending of an agent may take, from its first signal.
    pub ending_bound: Duration,
}

impl Bounds {
    /// The bounds both programs run with.
    pub const DEFAULT: Self = Self {
        connect_wait: Duration::from_secs(2),
        write_wait: Duration::from_secs(1),
        send_wait: Duration::from_secs(1),
        tick: Duration::from_millis(100),
        plan_wait: Duration::from_secs(50),
        report_deadline: Duration::from_secs(6),
        go_wait: Duration::from_secs(5),
        exec_wait: Duration::from_secs(5),
        request_wait: Duration::from_secs(15),
        orphan_wait: Duration::from_secs(20),
        short_collect: Duration::from_secs(2),
        gate_life: Duration::from_secs(20),
        hello_deadline: Duration::from_secs(5),
        verify_deadline: Duration::from_secs(10),
        copy_deadline: Duration::from_secs(25),
        admit_phase: Duration::from_secs(40),
        report_frame_wait: Duration::from_secs(8),
        go_deadline: Duration::from_secs(3),
        executed_wait: Duration::from_secs(8),
        image_phase: Duration::from_secs(12),
        hand_over_wait: Duration::from_secs(5),
        helper_room: 3,
        start_lock_wait: Duration::from_secs(10),
        session_budget: Duration::from_secs(3),
        collect_wait: Duration::from_secs(5),
        cleanup_wait: Duration::from_secs(1),
        ending_bound: Duration::from_secs(16),
    };

    /// The default bounds with every wait divided by `divisor`, for a case that has to see a
    /// bound run out in a short time. The count of rooms stays as it is, and the relations between
    /// the waits that rest on a sum of whole seconds do not hold for a divisor above one.
    ///
    /// # Panics
    ///
    /// Panics when `divisor` is zero.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn shortened(divisor: u32) -> Self {
        let shorter = |wait: Duration| wait / divisor;
        let default = Self::DEFAULT;
        Self {
            connect_wait: shorter(default.connect_wait),
            write_wait: shorter(default.write_wait),
            send_wait: shorter(default.send_wait),
            tick: shorter(default.tick),
            plan_wait: shorter(default.plan_wait),
            report_deadline: shorter(default.report_deadline),
            go_wait: shorter(default.go_wait),
            exec_wait: shorter(default.exec_wait),
            request_wait: shorter(default.request_wait),
            orphan_wait: shorter(default.orphan_wait),
            short_collect: shorter(default.short_collect),
            gate_life: shorter(default.gate_life),
            hello_deadline: shorter(default.hello_deadline),
            verify_deadline: shorter(default.verify_deadline),
            copy_deadline: shorter(default.copy_deadline),
            admit_phase: shorter(default.admit_phase),
            report_frame_wait: shorter(default.report_frame_wait),
            go_deadline: shorter(default.go_deadline),
            executed_wait: shorter(default.executed_wait),
            image_phase: shorter(default.image_phase),
            hand_over_wait: shorter(default.hand_over_wait),
            helper_room: default.helper_room,
            start_lock_wait: shorter(default.start_lock_wait),
            session_budget: shorter(default.session_budget),
            collect_wait: shorter(default.collect_wait),
            cleanup_wait: shorter(default.cleanup_wait),
            ending_bound: shorter(default.ending_bound),
        }
    }
}
