//! A step that a test holds on its thread, in a runtime that has no other thread to run on.
//!
//! The pauses of this host's own tests stop a step where it stands: the step says it has arrived
//! and waits on a standard-library channel until the test lets it go. A step that runs inside a
//! task waits on the thread of a runtime worker, and a worker that blocked would take with it
//! what only a worker does: the runtime stops firing its own timers, and a case waiting on one
//! waits for good. The case holds a step on the only worker of a runtime and asks a timer to fire
//! meanwhile.

use std::time::Duration;

use tokio::task::JoinHandle;

/// How long the case waits for something that a runtime does at once.
const PATIENCE: Duration = Duration::from_secs(10);

/// Waits until the held step has arrived at its pause, asks a timer to fire while it stands there,
/// lets it go and says whether the timer fired.
///
/// The case waits on the standard library's channels, which need no timer of the runtime, so a
/// runtime that stopped its timers fails the case instead of holding it.
async fn timer_fires_while_held(
    arrived: std::sync::mpsc::Receiver<()>,
    release: impl FnOnce(),
    held: JoinHandle<()>,
) -> bool {
    tokio::task::spawn_blocking(move || arrived.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("the held step arrives at its pause");
    let (fired, heard) = std::sync::mpsc::channel();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = fired.send(());
    });
    let fired = heard.recv_timeout(PATIENCE).is_ok();
    release();
    held.await.expect("the held step ends once it is let go");
    fired
}

/// A thread pause that holds a step in a task leaves the runtime's timers running.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_thread_pause_held_in_a_task_leaves_the_runtimes_timers_running() {
    let pause = std::sync::Arc::new(super::ThreadPause::default());
    let (arrived, go) = pause.arm();
    let held = tokio::spawn({
        let pause = std::sync::Arc::clone(&pause);
        async move { pause.wait() }
    });
    assert!(
        timer_fires_while_held(arrived, move || go.send(()).expect("the step waits"), held).await,
        "a timer that fell due while a step was held did not fire"
    );
}

/// A blocking pause that holds a step in a task leaves the runtime's timers running.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_blocking_pause_held_in_a_task_leaves_the_runtimes_timers_running() {
    let pause = std::sync::Arc::new(super::BlockingPause::default());
    let (arrived, go) = pause.arm();
    let held = tokio::spawn({
        let pause = std::sync::Arc::clone(&pause);
        async move { pause.wait() }
    });
    assert!(
        timer_fires_while_held(arrived, move || go.send(()).expect("the step waits"), held).await,
        "a timer that fell due while a step was held did not fire"
    );
}

/// An attention pause that holds a step in a task leaves the runtime's timers running.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn an_attention_pause_held_in_a_task_leaves_the_runtimes_timers_running() {
    let pause = std::sync::Arc::new(crate::attention::Pause::default());
    let (arrived, go) = pause.arm();
    let held = tokio::spawn({
        let pause = std::sync::Arc::clone(&pause);
        async move { pause.wait() }
    });
    assert!(
        timer_fires_while_held(arrived, move || go.send(()).expect("the step waits"), held).await,
        "a timer that fell due while a step was held did not fire"
    );
}
