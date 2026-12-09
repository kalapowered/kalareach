//! A glance: what a paired device is told of what each of up to sixty-four sessions is doing.
//!
//! The device names the sessions. The host decides the call once, tests each session against the
//! grant's selectors, asks the worker of each session that passes, all together under one bound,
//! and decides the call again before it answers. A session that the selectors do not admit has no
//! entry, and its worker is never asked; a worker that does not answer in time, or answers in a
//! way that cannot be shown, gives a session whose state is not available.

use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

/// How long a glance waits, in all and for each worker.
///
/// Neither bound covers what comes before the batch, which is the decision of the call and the
/// test of each session against the grant's selectors, nor the write of the answer to the device.
#[derive(Clone, Copy, Debug)]
#[expect(dead_code, reason = "the handler of the glance is the first caller")]
pub(super) struct GlanceBounds {
    /// How long one worker is given, from the wait for its link's slot to the end of its answer.
    pub(super) worker: Duration,
    /// How long the batch is given, from the first lookup of a session's worker to the last
    /// answer: the lookup and the check that the worker's level carries the read stand inside it.
    pub(super) batch: Duration,
}

impl GlanceBounds {
    /// What a glance is held to: two seconds for each worker, and half a second more for the
    /// batch, so that a worker that takes all of its time is still heard.
    #[expect(dead_code, reason = "the handler of the glance is the first caller")]
    pub(super) const STANDING: Self = Self {
        worker: Duration::from_secs(2),
        batch: Duration::from_millis(2_500),
    };
}

/// Runs `reads` together and returns what each answered, in their order. A read that has not
/// answered when `bound` ends is dropped, so that nothing it was waiting on goes on, and its place
/// holds nothing.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the handler of the glance is the first caller")
)]
pub(super) async fn together_within<T, F>(bound: Duration, reads: Vec<F>) -> Vec<Option<T>>
where
    F: Future<Output = T>,
{
    let mut waiting: Vec<Option<Pin<Box<F>>>> =
        reads.into_iter().map(|r| Some(Box::pin(r))).collect();
    let mut answers: Vec<Option<T>> = waiting.iter().map(|_| None).collect();
    let all = std::future::poll_fn(|cx| {
        let mut unfinished = false;
        for (read, answer) in waiting.iter_mut().zip(answers.iter_mut()) {
            let Some(pending) = read else { continue };
            match pending.as_mut().poll(cx) {
                Poll::Ready(value) => {
                    *answer = Some(value);
                    // What a finished read held is let go now, not when the batch ends.
                    *read = None;
                }
                Poll::Pending => unfinished = true,
            }
        }
        if unfinished {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    });
    let _ = tokio::time::timeout(bound, all).await;
    drop(waiting);
    answers
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::together_within;

    /// How long a case may run in all, on the real clock. Nothing is decided by it: a case that
    /// does not end by itself is the one thing that runs it out.
    const CASE_DEADLINE: Duration = Duration::from_secs(60);

    /// The bound a case injects where it waits for the bound to end the batch.
    const SHORT_BOUND: Duration = Duration::from_millis(100);

    /// Counts how many of its kind were dropped.
    struct Dropped(Arc<AtomicUsize>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The answers of reads that finish in the reverse of the order they were given in are kept in
    /// the order they were given in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn answers_keep_the_order_of_the_reads_that_made_them() {
        tokio::time::timeout(CASE_DEADLINE, async {
            let (first_tx, first_rx) = oneshot::channel::<u8>();
            let (second_tx, second_rx) = oneshot::channel::<u8>();
            let (third_tx, third_rx) = oneshot::channel::<u8>();
            let reads = vec![first_rx, second_rx, third_rx];
            let reads = reads
                .into_iter()
                .map(|rx| async move { rx.await.expect("the read is sent its answer") });
            let (answers, ()) =
                tokio::join!(together_within(CASE_DEADLINE, reads.collect()), async {
                    third_tx.send(3).expect("the third read waits");
                    second_tx.send(2).expect("the second read waits");
                    first_tx.send(1).expect("the first read waits");
                });
            assert_eq!(answers, vec![Some(1), Some(2), Some(3)]);
        })
        .await
        .expect("the case ends in time");
    }

    /// A read that has not answered when the bound ends has no answer, and is dropped before the
    /// batch returns: what it held is let go, and it cannot go on to answer later. The reads that
    /// did answer keep their answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_that_has_not_answered_at_the_bound_is_dropped() {
        tokio::time::timeout(CASE_DEADLINE, async {
            let dropped = Arc::new(AtomicUsize::new(0));
            let held = Dropped(Arc::clone(&dropped));
            let reads: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = u8>>>> = vec![
                Box::pin(async { 7 }),
                Box::pin(async move {
                    let _held = held;
                    std::future::pending::<u8>().await
                }),
            ];
            let answers = together_within(SHORT_BOUND, reads).await;
            assert_eq!(answers, vec![Some(7), None]);
            assert_eq!(dropped.load(Ordering::SeqCst), 1, "the read was dropped");
        })
        .await
        .expect("the case ends in time");
    }

    /// A batch with nothing in it ends at once, whatever its bound.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_batch_with_no_reads_ends_at_once() {
        tokio::time::timeout(CASE_DEADLINE, async {
            let none: Vec<std::future::Ready<u8>> = Vec::new();
            let answers = together_within(Duration::from_secs(600), none).await;
            assert!(answers.is_empty());
        })
        .await
        .expect("the case ends in time");
    }
}
