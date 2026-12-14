//! Shutdown for workers on a test's private multithread runtime.

use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_ipc::testing::{Serving, TempHost};
use kr_protocol::session::ClosureReason;
use kr_worker::runtime::SessionRuntime;

/// Drop before the temporary host and after all clients and test stalls.
pub struct Shutdown {
    workers: Vec<(Arc<SessionRuntime>, Option<Serving>)>,
    trees: Vec<Arc<TempHost>>,
}

impl Shutdown {
    #[must_use]
    pub fn new(runtime: &Arc<SessionRuntime>, serving: Option<Serving>) -> Self {
        Self {
            workers: vec![(Arc::clone(runtime), serving)],
            trees: Vec::new(),
        }
    }

    #[allow(dead_code, reason = "only fixtures with private trees need this")]
    #[must_use]
    pub fn with_tree(mut self, tree: &Arc<TempHost>) -> Self {
        self.trees.push(Arc::clone(tree));
        self
    }

    #[allow(
        dead_code,
        reason = "only the two-session snapshot case shares its runtime"
    )]
    pub fn also_stop(&mut self, other: &mut Self) {
        self.workers.append(&mut other.workers);
        self.trees.append(&mut other.trees);
    }

    fn finish(&mut self) {
        if self.workers.is_empty() {
            return;
        }
        // Keep both directories on any incomplete shutdown, even during unwinding.
        let trees = ManuallyDrop::new(std::mem::take(&mut self.trees));
        assert!(tokio::task::try_id().is_none());
        let handle = tokio::runtime::Handle::current();
        let metrics = handle.metrics();
        tokio::task::block_in_place(|| {
            let deadline = Instant::now() + Duration::from_secs(20);
            // A stalled lock or writer must neither block a peer nor hold the Tokio pool open.
            let mut workers = Vec::new();
            for (runtime, serving) in self.workers.drain(..) {
                let handle = handle.clone();
                workers.push(std::thread::spawn(move || {
                    let _entered = handle.enter();
                    settle(&runtime, serving, deadline);
                }));
            }
            let mut result = Ok(());
            loop {
                for worker in workers.extract_if(.., |worker| worker.is_finished()) {
                    result = result.and(worker.join());
                }
                if workers.is_empty() && metrics.num_alive_tasks() == 0 {
                    break;
                }
                if Instant::now() >= deadline {
                    if let Err(error) = result {
                        resume_unwind(error);
                    }
                    panic!(
                        "fixture shutdown timed out: {} workers and {} tasks still active",
                        workers.len(),
                        metrics.num_alive_tasks()
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if let Err(error) = result {
                resume_unwind(error);
            }
        });
        drop(ManuallyDrop::into_inner(trees));
    }
}

fn settle(runtime: &Arc<SessionRuntime>, serving: Option<Serving>, deadline: Instant) {
    let drained = catch_unwind(AssertUnwindSafe(|| {
        let mut session = runtime
            .session_within(deadline.saturating_duration_since(Instant::now()))
            .expect("fixture session");
        let (_, gate) = runtime.close_locked(&mut session, ClosureReason::CloseRequested);
        drop(session);
        gate.release();
        loop {
            if let Some(mut session) = runtime.try_session()
                && session.closure().is_some()
            {
                return session.take_owned_writer_for_tests();
            }
            assert!(Instant::now() < deadline, "fixture drain timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }));
    // Even a failed close must cancel supervision. Join the writer without a session lock.
    drop(serving);
    let stopped = catch_unwind(AssertUnwindSafe(|| {
        assert!(
            runtime.stop_tasks_for_tests(deadline),
            "fixture tasks did not stop"
        );
    }));
    let writer = match drained {
        Ok(writer) => writer,
        Err(error) => resume_unwind(error),
    };
    let written = writer.is_none_or(|writer| writer.finish_for_tests());
    if let Err(error) = stopped {
        resume_unwind(error);
    }
    assert!(written, "fixture ownership writer failed");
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
