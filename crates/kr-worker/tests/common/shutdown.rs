//! Shutdown for one worker on a test's private multithread runtime.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_ipc::testing::Serving;
use kr_protocol::session::ClosureReason;
use kr_worker::runtime::SessionRuntime;

/// Drop before the temporary host and after all clients and test stalls.
pub struct Shutdown {
    runtime: Arc<SessionRuntime>,
    serving: Option<Serving>,
}

impl Shutdown {
    #[must_use]
    pub fn new(runtime: &Arc<SessionRuntime>, serving: Option<Serving>) -> Self {
        Self {
            runtime: Arc::clone(runtime),
            serving,
        }
    }

    fn finish(&mut self) {
        // The root future runs directly in block_on. It cannot wait for itself.
        assert!(tokio::task::try_id().is_none());
        let metrics = tokio::runtime::Handle::current().metrics();
        tokio::task::block_in_place(|| {
            let bound = Duration::from_secs(20);
            let deadline = Instant::now() + bound;
            let mut session = self.runtime.session_within(bound).expect("fixture session");
            let (_, gate) = self
                .runtime
                .close_locked(&mut session, ClosureReason::CloseRequested);
            drop(session);
            gate.release();
            while self
                .runtime
                .try_session()
                .is_none_or(|session| session.closure().is_none())
            {
                assert!(Instant::now() < deadline, "fixture drain timed out");
                std::thread::sleep(Duration::from_millis(10));
            }

            // A recorded closure does not wake supervision. Dropping the server
            // also requests cancellation without waiting for its children.
            drop(self.serving.take());
            assert!(
                self.runtime.stop_tasks_for_tests(deadline),
                "fixture tasks did not stop"
            );
            while metrics.num_alive_tasks() != 0 {
                assert!(
                    Instant::now() < deadline,
                    "fixture tasks still active: {}",
                    metrics.num_alive_tasks()
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        });
    }
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.finish()));
        } else {
            self.finish();
        }
    }
}
