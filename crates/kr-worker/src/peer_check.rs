//! What a Windows worker's own check of its host found, carried to the worker's ready report.
//!
//! A Windows host serves a gateway's socket only where the system names the process at the other
//! end of a Unix-domain socket. The check that asks is a probe of a few system calls and a private
//! folder, so a worker starts it on a thread of its own at its start, while its shell starts, and
//! reads the answer when it reports itself ready. A worker never waits for it longer than
//! [`PEER_CHECK_BOUND`] from that start, and a refusal never stops a start: the class is a value
//! handed to the report and nothing branches on it.
//!
//! The probe thread is an operating-system thread and not a task of the runtime's blocking pool: a
//! worker ends through the drop of its runtime, which waits for the pool's tasks, so a probe stuck
//! in a file call would hold the worker's exit. A thread that is cut keeps running and fills the
//! process's one cached answer as it finishes, which the gateway's bind and a launch's route read
//! as before; the report states nothing for it, and a daemon reads that as not known.

use std::time::Duration;

use kr_protocol::worker::GatewayPeerCheck;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// The longest a worker lets its check run, from its start, before it reports without it.
///
/// It is above the probe's own wait for its connection (two seconds), and below the daemon's wait
/// for a worker to report and the qualification bound (thirty seconds each).
pub const PEER_CHECK_BOUND: Duration = Duration::from_secs(5);

/// A check that is running on a thread of its own.
#[derive(Debug)]
pub struct PeerCheck {
    /// The check's last moment: its start and the bound.
    deadline: Instant,
    /// The thread's answer, or nothing where there is no check or no thread.
    answer: Option<oneshot::Receiver<Finished>>,
}

/// What the thread sends: the class, and the moment the check finished.
#[derive(Debug)]
struct Finished {
    class: GatewayPeerCheck,
    at: Instant,
}

impl PeerCheck {
    /// Starts the check this platform makes, if it makes one.
    ///
    /// A Windows worker starts the probe on a thread of its own; a worker of another platform has no
    /// such check and reports none.
    #[must_use]
    pub fn start() -> Self {
        #[cfg(windows)]
        {
            // A case's forced answer belongs to its own thread, so the probe thread is given it.
            #[cfg(any(test, feature = "testing"))]
            let forced = crate::windows::uds::the_forced_answer_of_this_thread();
            Self::start_with(PEER_CHECK_BOUND, move || {
                #[cfg(any(test, feature = "testing"))]
                let _forced = forced();
                let _ = crate::windows::uds::gateway_peer_check();
                GatewayPeerCheck::Passed
            })
        }
        #[cfg(not(windows))]
        {
            Self::none()
        }
    }

    /// No check: the report states none.
    #[must_use]
    pub fn none() -> Self {
        Self {
            deadline: Instant::now(),
            answer: None,
        }
    }

    /// Runs `probe` on a thread of its own, which counts only if it finishes within `bound` of this
    /// call.
    ///
    /// A thread that cannot be made is a check that is cut.
    #[must_use]
    pub fn start_with(
        bound: Duration,
        probe: impl FnOnce() -> GatewayPeerCheck + Send + 'static,
    ) -> Self {
        let deadline = Instant::now() + bound;
        let runtime = tokio::runtime::Handle::try_current().ok();
        let (send, answer) = oneshot::channel();
        let spawned = std::thread::Builder::new()
            .name("peer-check".to_owned())
            .spawn(move || {
                // The moment it finishes is read on the clock the wait uses.
                let _in_the_runtime = runtime.as_ref().map(tokio::runtime::Handle::enter);
                let class = probe();
                let at = Instant::now();
                // The receiver is gone once the worker has reported; nothing is owed to it then.
                let _ = send.send(Finished { class, at });
            });
        Self {
            deadline,
            answer: spawned.ok().map(|_| answer),
        }
    }

    /// What the check found, if it finished in time: the class to state in the ready report.
    ///
    /// The wait ends at the bound from the start, and a check that finished after it is cut even if
    /// its answer is already here, so the member's presence says that the check finished in time
    /// and not that the worker was slow to ask. A check that finished in time and waited for the
    /// worker is stated. A thread that ended without an answer, or never began, is a check that is
    /// cut.
    pub async fn report(self) -> Option<GatewayPeerCheck> {
        let answer = self.answer?;
        let left = self.deadline.saturating_duration_since(Instant::now());
        let finished = tokio::time::timeout(left, answer).await.ok()?.ok()?;
        (finished.at <= self.deadline).then_some(finished.class)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};

    use super::*;

    /// A worker that makes no check states none, and a worker of a platform that is not Windows is
    /// one.
    #[tokio::test]
    async fn a_worker_that_makes_no_check_reports_none() {
        assert_eq!(PeerCheck::none().report().await, None);
        #[cfg(not(windows))]
        assert_eq!(
            PeerCheck::start().report().await,
            None,
            "a worker that is not a Windows worker states no class"
        );
    }

    /// A check that finishes within its bound is stated as the class it found, whatever the class.
    #[tokio::test]
    async fn a_check_that_finishes_in_time_is_stated() {
        for class in [
            GatewayPeerCheck::Passed,
            GatewayPeerCheck::CallFailed,
            GatewayPeerCheck::Other,
        ] {
            assert_eq!(
                PeerCheck::start_with(PEER_CHECK_BOUND, move || class)
                    .report()
                    .await,
                Some(class)
            );
        }
    }

    /// A probe the bound cuts leaves the member out, and the worker goes on: the wait ends at the
    /// bound whether or not the probe ever finishes. The probe is held until a task releases it at
    /// twice the bound, and the task sets a flag as it does. A wait that ends at the bound returns
    /// before the task runs, so the flag is clear; a wait that has no bound ends only when the
    /// probe does, after the flag is set.
    #[tokio::test(start_paused = true)]
    async fn a_probe_the_bound_cuts_leaves_the_member_out() {
        let (release, held) = mpsc::channel::<()>();
        let released = Arc::new(AtomicBool::new(false));
        let check = PeerCheck::start_with(PEER_CHECK_BOUND, move || {
            let _ = held.recv();
            GatewayPeerCheck::Passed
        });
        let releasing = tokio::spawn({
            let released = Arc::clone(&released);
            async move {
                tokio::time::sleep(PEER_CHECK_BOUND * 2).await;
                released.store(true, Ordering::SeqCst);
                let _ = release.send(());
            }
        });
        let reported = check.report().await;
        let was_released = released.load(Ordering::SeqCst);
        releasing.abort();
        assert!(
            !was_released,
            "the wait ended only when the probe was released, at twice the bound"
        );
        assert_eq!(reported, None, "the member is left out");
    }

    /// A check that finished after its bound is cut even when its answer is already in the channel
    /// when the worker asks, and a worker that asks late does not make a late answer a timely one.
    #[tokio::test(start_paused = true)]
    async fn a_check_that_finished_after_its_bound_is_cut() {
        let (release, held) = mpsc::channel::<()>();
        let check = PeerCheck::start_with(PEER_CHECK_BOUND, move || {
            let _ = held.recv();
            GatewayPeerCheck::Passed
        });
        tokio::time::advance(PEER_CHECK_BOUND + Duration::from_secs(1)).await;
        release
            .send(())
            .expect("the probe is waiting for its release");
        // The answer is in the channel before the worker asks, as when its shell took longer.
        let answer = check.answer.as_ref().expect("a thread was made");
        while answer.is_empty() {
            tokio::task::yield_now().await;
        }
        let reported = check.report().await;
        assert_eq!(
            reported, None,
            "a check that finished after its bound is not stated"
        );
    }

    /// A check whose thread ended with no answer is cut, and so is one that panicked.
    #[tokio::test]
    async fn a_check_that_panicked_is_cut() {
        let check = PeerCheck::start_with(PEER_CHECK_BOUND, || {
            std::panic::resume_unwind(Box::new("the probe's own fault"))
        });
        assert_eq!(check.report().await, None);
    }
}
