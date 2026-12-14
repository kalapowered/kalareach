//! Shutdown for workers on a test's private multithread runtime.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_ipc::testing::Serving;
use kr_protocol::session::ClosureReason;
use kr_worker::runtime::SessionRuntime;

/// Drop before the temporary host and after all clients and test stalls.
pub struct Shutdown {
    workers: Vec<(Arc<SessionRuntime>, Option<Serving>)>,
}

impl Shutdown {
    #[must_use]
    pub fn new(runtime: &Arc<SessionRuntime>, serving: Option<Serving>) -> Self {
        Self {
            workers: vec![(Arc::clone(runtime), serving)],
        }
    }

    #[allow(
        dead_code,
        reason = "only the two-session snapshot case shares its runtime"
    )]
    pub fn also_stop(&mut self, other: &mut Self) {
        self.workers.append(&mut other.workers);
    }

    fn finish(&mut self) {
        if self.workers.is_empty() {
            return;
        }
        // The root future runs directly in block_on. It cannot wait for itself.
        assert!(tokio::task::try_id().is_none());
        let metrics = tokio::runtime::Handle::current().metrics();
        tokio::task::block_in_place(|| {
            let deadline = Instant::now() + Duration::from_secs(20);
            // A failed assertion can poison one session. Finish all peers before
            // propagating the first error, even if the first close failed.
            let mut starts = Vec::with_capacity(self.workers.len());
            for (runtime, _) in &self.workers {
                starts.push(catch_unwind(AssertUnwindSafe(|| {
                    let mut session = runtime
                        .session_within(deadline.saturating_duration_since(Instant::now()))
                        .expect("fixture session");
                    let (_, gate) =
                        runtime.close_locked(&mut session, ClosureReason::CloseRequested);
                    drop(session);
                    gate.release();
                })));
            }
            let mut result = Ok(());
            for ((runtime, serving), started) in self.workers.iter_mut().zip(starts) {
                let drained = started.and_then(|()| {
                    catch_unwind(AssertUnwindSafe(|| {
                        while runtime
                            .try_session()
                            .is_none_or(|session| session.closure().is_none())
                        {
                            assert!(Instant::now() < deadline, "fixture drain timed out");
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }))
                });
                // A closure record does not wake supervision. Even a failed close
                // must stop the server and cancel this worker's tasks.
                drop(serving.take());
                let stopped = catch_unwind(AssertUnwindSafe(|| {
                    assert!(
                        runtime.stop_tasks_for_tests(deadline),
                        "fixture tasks did not stop"
                    );
                }));
                result = result.and(drained).and(stopped);
            }
            while metrics.num_alive_tasks() != 0 {
                assert!(
                    Instant::now() < deadline,
                    "fixture tasks still active: {}",
                    metrics.num_alive_tasks()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            if let Err(error) = result {
                resume_unwind(error);
            }
        });
    }
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = catch_unwind(AssertUnwindSafe(|| self.finish()));
        } else {
            self.finish();
        }
    }
}
