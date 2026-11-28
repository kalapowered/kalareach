//! A closure that is not recorded within the watcher's first minute.
//!
//! A close whose worker waits on a stalled store can take longer than the watcher's first minute to
//! end. The watcher does not give the session up then: it goes on looking, less often and holding
//! the daemon only weakly, until the closure is recorded, and a session has one such watcher. The
//! cases set the minute and the look short, and keep the session from being closed by holding its
//! recovery, which is what makes a look find nothing to record.

use std::sync::Arc;
use std::time::Duration;

use kr_ipc::testing::TempHost;
use kr_protocol::ids::SessionId;
use kr_protocol::session::ClosureReason;

use super::a_migration_and_a_recovery_of_one_session::{closure_of, written_journal};
use super::a_previous_boot_left_to_a_held_recovery::recorded_ended_worker;
use crate::service::Controller;
use crate::service::net::tests::daemon;

/// The first phase of a watch, as these cases set it.
const FIRST_PHASE: Duration = Duration::from_millis(300);
/// The look of the slow phase, as these cases set it.
const SLOW_LOOK: Duration = Duration::from_millis(50);
/// How long a case waits for something that must happen, which fails a wait that never ends and is
/// not a measurement.
const PATIENCE: Duration = Duration::from_secs(20);

/// Waits until `condition` holds and says so, or says that it did not hold within [`PATIENCE`]. The
/// case states what it expected, in its own body, from what this returns.
async fn waited_for(mut condition: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    while !condition() {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

fn slow_watchers_of(controller: &Controller, session_id: SessionId) -> usize {
    usize::from(
        controller
            .slow_closure_watches
            .lock()
            .expect("the set is not poisoned")
            .contains(&session_id),
    )
}

/// A session whose worker has ended, whose closure is not recorded because another recovery holds
/// the session, and two watchers of it that have begun.
struct Held {
    controller: Arc<Controller>,
    session_id: SessionId,
    recovery: crate::archive::RecoveryOwnership,
    watchers: [tokio::task::JoinHandle<()>; 2],
}

impl Held {
    async fn made(temp: &TempHost) -> Self {
        let controller = daemon(temp).await;
        controller.set_closure_watch_bounds_for_tests(FIRST_PHASE, SLOW_LOOK);
        let session_id = recorded_ended_worker(&controller, temp).await;
        let display = controller
            .registry
            .lock()
            .await
            .workers()
            .expect("the registry answers")
            .into_iter()
            .find(|row| row.session_id == session_id)
            .expect("the worker is recorded")
            .display_number;
        written_journal(&controller, session_id, Some(&closure_of(session_id)));
        let ended = kr_ipc::identity::ended_process_identity(4_000_003);
        let recovery = controller
            .archive()
            .take_ownership(session_id, display, &ended)
            .expect("a recovery holds the session");
        let watch = || {
            tokio::spawn(
                Arc::clone(&controller).watch_closure(session_id, ClosureReason::CloseRequested),
            )
        };
        let watchers = [watch(), watch()];
        Self {
            controller,
            session_id,
            recovery,
            watchers,
        }
    }
}

/// The watch of a closure that is not recorded in its first phase goes on, with one watcher for
/// each session, and records the closure at the first look after the session is free; and the
/// second watcher of the session ends with its first phase.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closure_not_recorded_in_the_first_phase_is_watched_on_by_one_watcher() {
    let temp = TempHost::create();
    let held = Held::made(&temp).await;
    let Held {
        controller,
        session_id,
        recovery,
        watchers,
    } = held;
    let went_on = waited_for(|| slow_watchers_of(&controller, session_id) == 1).await;
    assert!(
        went_on,
        "a watcher goes on past the first phase, and is the session's one slow watcher"
    );
    let other_ended = waited_for(|| {
        watchers
            .iter()
            .filter(|watcher| watcher.is_finished())
            .count()
            == 1
    })
    .await;
    assert!(
        other_ended,
        "the other watcher of the session ends with its first phase"
    );
    // Past several looks of the slow phase, with the session still held.
    tokio::time::sleep(SLOW_LOOK * 6).await;
    assert_eq!(
        watchers
            .iter()
            .filter(|watcher| watcher.is_finished())
            .count(),
        1,
        "one watcher stays and looks again"
    );
    assert_eq!(slow_watchers_of(&controller, session_id), 1);
    assert!(
        controller
            .registry
            .lock()
            .await
            .closure(session_id)
            .expect("the registry answers")
            .is_none(),
        "no closure is recorded from under the recovery"
    );

    drop(recovery);
    let [first, second] = watchers;
    for watcher in [first, second] {
        tokio::time::timeout(PATIENCE, watcher)
            .await
            .expect("the watcher ends once the closure is recorded")
            .expect("the watcher did not panic");
    }
    assert!(
        controller
            .registry
            .lock()
            .await
            .closure(session_id)
            .expect("the registry answers")
            .is_some(),
        "the slow watcher recorded the closure"
    );
    assert_eq!(
        slow_watchers_of(&controller, session_id),
        0,
        "the watcher gave its place back"
    );
}

/// A slow watcher holds the daemon only weakly: a daemon let go while the watcher waits is not
/// kept alive by it, and the watcher ends at its next look.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_watcher_does_not_keep_the_daemon_alive() {
    let temp = TempHost::create();
    let held = Held::made(&temp).await;
    let Held {
        controller,
        session_id,
        recovery,
        watchers,
    } = held;
    let went_on = waited_for(|| slow_watchers_of(&controller, session_id) == 1).await;
    assert!(went_on, "a watcher goes on past the first phase");
    let weak = Arc::downgrade(&controller);
    drop(controller);
    let let_go = waited_for(|| weak.strong_count() == 0).await;
    assert!(
        let_go,
        "the daemon is let go while a watcher waits for the closure"
    );
    for watcher in watchers {
        tokio::time::timeout(PATIENCE, watcher)
            .await
            .expect("the watcher ends once the daemon is gone")
            .expect("the watcher did not panic");
    }
    drop(recovery);
}
