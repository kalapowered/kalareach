//! The stop of a call over connections whose writers are held or cut: where the stop is written,
//! how often, and what the call is told. Time is paused, so a bound is read from the clock the stop
//! itself reads, and nothing sleeps.

use std::sync::Arc;
use std::time::Duration;

use kr_client::transport::ControlTransport;
use kr_client::{ClientError, Session};
use kr_protocol::ids::{ActionId, VoiceSessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::U64;
use kr_protocol::voice_host::{VoiceControlArm, VoiceControlParams};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::Timings;
use super::host::{CallHost, HostReach};
use super::host_control::{CloseEvidence, HostLink, SessionLink};
use super::owner::{Stopped, stop_and_read};
use super::view::HostEnd;
use super::writer_stand_in::{Fate, ReachStandIn, WriterStandIn, call_host};

/// The connection a call was started on, and the connections that are opened for it after.
struct Scene {
    host: CallHost,
    held: Arc<WriterStandIn>,
    /// The connections the reach opens, in the order it hands them out.
    queued: Vec<(Arc<Session>, Arc<WriterStandIn>)>,
    reach: Arc<ReachStandIn>,
}

/// A call's connection, with `queued` more that the reach opens when it is asked for one.
fn scene(queued: u8) -> Scene {
    let (session, held) = WriterStandIn::session(1);
    let host = call_host(session);
    let queued: Vec<_> = (0..queued)
        .map(|byte| WriterStandIn::session(10 + byte))
        .collect();
    let reach = ReachStandIn::new(
        host.clone(),
        queued.iter().map(|(session, _)| Arc::clone(session)),
    );
    Scene {
        host,
        held,
        queued,
        reach,
    }
}

/// Stops the call the way the owner does when it ends it.
async fn stop(scene: &Scene, timings: Timings) -> Stopped {
    let reach: Arc<dyn HostReach> = scene.reach.clone();
    stop_and_read(
        &reach,
        &scene.host,
        VoiceSessionId::new(kr_ipc::new_uuid()),
        timings,
        false,
        &CloseEvidence::default(),
    )
    .await
}

/// A heartbeat written to `session` on a task of its own, which a time-out drops in the owner's
/// control.
fn beat(scene: &Scene, session: &Arc<Session>) -> JoinHandle<()> {
    let link = SessionLink::new(
        Arc::clone(session),
        scene.host.environment_id,
        Timings::default().host_silent,
    );
    let params = VoiceControlParams {
        voice_session_id: VoiceSessionId::new(kr_ipc::new_uuid()),
        arm: VoiceControlArm::Heartbeat {
            after_seq: U64::new(0),
        },
    };
    tokio::spawn(async move {
        let _ = link
            .control(ActionId::new(kr_ipc::new_uuid()), &params)
            .await;
    })
}

/// Lets every task that can run do so, with the clock where it is.
async fn let_the_tasks_run() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// Lets the tasks run, with the clock where it is, until `holds`; whether it did.
async fn until_it_holds(holds: impl Fn() -> bool) -> bool {
    for _ in 0..50 {
        if holds() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    holds()
}

/// Whether a connection's book of actions is empty, after the tasks that settle what a cut write
/// left have run.
async fn the_book_is_empty(session: &Session) -> bool {
    for _ in 0..50 {
        if session.submitted_actions().await.is_empty() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    false
}

/// A stop that goes to a connection whose writer is held by a heartbeat that is then cut: the
/// connection ends with the cut frame, so none of the stop went, and it goes once on another
/// connection.
#[tokio::test(start_paused = true)]
async fn a_stop_that_waits_behind_a_frame_that_is_cut_goes_once_on_another_connection() {
    let scene = scene(2);
    scene.held.script(Method::VoiceControl, [Fate::Park]);
    let heartbeat = beat(&scene, &scene.host.session);
    scene.held.until_started(Method::VoiceControl, 1).await;

    // The stop waits for the writer behind the heartbeat; the heartbeat is dropped inside its frame.
    let cutting = async {
        scene.held.until_started(Method::VoiceStop, 1).await;
        heartbeat.abort();
        let _ = heartbeat.await;
    };
    let (stopped, ()) = tokio::join!(stop(&scene, Timings::default()), cutting);

    assert!(
        matches!(stopped.end, HostEnd::Revoked { .. }),
        "{:?}",
        stopped.end
    );
    assert!(stopped.may_have_reached);
    assert_eq!(scene.held.counts(Method::VoiceControl).cut, 1);
    assert_eq!(
        scene.held.counts(Method::VoiceStop).whole,
        0,
        "the connection that was cut took no stop"
    );
    let (second, second_connection) = &scene.queued[0];
    assert_eq!(
        second_connection.counts(Method::VoiceStop).whole,
        1,
        "the connection opened for it took the stop once"
    );
    assert_eq!(scene.reach.opened(), 1);
    assert!(the_book_is_empty(&scene.host.session).await);
    assert!(the_book_is_empty(second).await);
}

/// A stop whose connection's writer is held by a frame that is never cut waits for its own bound
/// and then goes once on another connection, opened with the held one avoided: the held connection
/// stands and can write, so it would be handed back if it were not avoided.
#[tokio::test(start_paused = true)]
async fn a_stop_the_writer_does_not_take_in_time_goes_once_on_another_connection() {
    let scene = scene(2);
    scene.held.script(Method::VoiceControl, [Fate::Park]);
    let heartbeat = beat(&scene, &scene.host.session);
    scene.held.until_started(Method::VoiceControl, 1).await;
    let timings = Timings::default();
    let began = Instant::now();

    let stopped = stop(&scene, timings).await;

    assert!(
        matches!(stopped.end, HostEnd::Revoked { .. }),
        "{:?}",
        stopped.end
    );
    assert!(stopped.may_have_reached);
    assert_eq!(
        began.elapsed(),
        timings.stop_write_within,
        "the other connection took the stop when the time for the write ran out"
    );
    assert_eq!(scene.held.counts(Method::VoiceStop).whole, 0);
    assert_eq!(scene.queued[0].1.counts(Method::VoiceStop).whole, 1);
    assert_eq!(scene.reach.opened(), 1);

    scene.held.release_parked();
    heartbeat.await.expect("the heartbeat ended");
}

/// A stop whose connection's writer is held waits for the writer for the time its write is bound
/// by, and no longer: just before that time ends no other connection has been asked for, and just
/// after it the stop is on its way to one. The clock is moved by hand and what is read after each
/// move is what the connections were asked, never the clock.
#[tokio::test(start_paused = true)]
async fn a_stop_waits_for_a_held_writer_until_its_bound_and_not_beyond_it() {
    let scene = scene(2);
    scene.held.script(Method::VoiceControl, [Fate::Park]);
    let heartbeat = beat(&scene, &scene.host.session);
    scene.held.until_started(Method::VoiceControl, 1).await;
    let timings = Timings::default();

    let moving = async {
        scene.held.until_started(Method::VoiceStop, 1).await;
        tokio::time::advance(timings.stop_write_within - Duration::from_millis(1)).await;
        let_the_tasks_run().await;
        assert_eq!(
            scene.reach.asked(),
            0,
            "the stop still waits for the writer just before its bound"
        );
        tokio::time::advance(Duration::from_millis(2)).await;
        let asked = until_it_holds(|| scene.reach.asked() == 1).await;
        assert!(
            asked,
            "another connection was asked for as soon as the bound had ended"
        );
    };
    let (stopped, ()) = tokio::join!(stop(&scene, timings), moving);

    assert!(
        matches!(stopped.end, HostEnd::Revoked { .. }),
        "{:?}",
        stopped.end
    );
    scene.held.release_parked();
    heartbeat.await.expect("the heartbeat ended");
}

/// A stop whose own frame is still being written when its bound ends is cut, and the connection
/// ends with it. What went of it cannot be taken back, so it is not sent again, and the call is
/// told the stop may have reached the host.
#[tokio::test(start_paused = true)]
async fn a_stop_whose_own_frame_is_still_being_written_at_its_bound_is_cut_and_not_sent_again() {
    let scene = scene(1);
    scene.held.script(Method::VoiceStop, [Fate::Park]);
    let timings = Timings::default();
    let began = Instant::now();

    let stopped = stop(&scene, timings).await;

    assert!(
        matches!(&stopped.end, HostEnd::NotTold { words }
            if *words == ClientError::ConnectionEnded.to_string()),
        "{:?}",
        stopped.end
    );
    assert!(stopped.may_have_reached);
    assert_eq!(
        began.elapsed(),
        timings.stop_write_within,
        "the frame was cut when the time for the write ran out"
    );
    assert_eq!(scene.held.counts(Method::VoiceStop).cut, 1);
    assert!(
        scene.held.is_closed(),
        "the connection ended with the cut frame"
    );
    assert_eq!(scene.reach.asked(), 0, "no other connection was asked for");
    assert_eq!(scene.reach.opened(), 0);
}

/// A stop whose own frame the writer cuts, with the connection, may have reached the host. It is
/// not sent again on another connection, though one is open, and the revocation stays owed.
#[tokio::test(start_paused = true)]
async fn a_stop_cut_inside_its_own_frame_is_not_sent_again() {
    let scene = scene(1);
    scene.held.script(Method::VoiceStop, [Fate::Cut]);

    let stopped = stop(&scene, Timings::default()).await;

    assert!(
        matches!(stopped.end, HostEnd::NotTold { .. }),
        "{:?}",
        stopped.end
    );
    assert!(stopped.may_have_reached);
    assert!(
        stopped.end.owed_reason().is_some(),
        "the revocation is owed"
    );
    assert_eq!(scene.held.counts(Method::VoiceStop).cut, 1);
    assert_eq!(scene.reach.asked(), 0, "no other connection was asked for");
    assert_eq!(scene.reach.opened(), 0);
    assert_eq!(scene.queued[0].1.counts(Method::VoiceStop).whole, 0);
}

/// A stop that went whole, on a connection that ended before the host's answer came, may have been
/// carried out. It is not sent again on another connection.
#[tokio::test(start_paused = true)]
async fn a_stop_written_whole_whose_connection_ends_before_the_answer_is_not_sent_again() {
    let scene = scene(1);
    scene.held.script(Method::VoiceStop, [Fate::WholeThenEnd]);

    let stopped = stop(&scene, Timings::default()).await;

    assert!(
        matches!(stopped.end, HostEnd::NotTold { .. }),
        "{:?}",
        stopped.end
    );
    assert!(stopped.may_have_reached);
    assert_eq!(scene.held.counts(Method::VoiceStop).whole, 1);
    assert_eq!(scene.reach.asked(), 0, "no other connection was asked for");
    assert_eq!(scene.reach.opened(), 0);
    assert_eq!(scene.queued[0].1.counts(Method::VoiceStop).whole, 0);
}

/// A stop that went whole and that nothing answers ends at the bound the host is given, and is not
/// sent again on another connection.
#[tokio::test(start_paused = true)]
async fn a_stop_written_whole_and_not_answered_is_not_sent_again() {
    let scene = scene(1);
    scene
        .held
        .script(Method::VoiceStop, [Fate::WholeUnanswered]);

    let stopped = stop(&scene, Timings::default()).await;

    assert!(
        matches!(stopped.end, HostEnd::NotTold { .. }),
        "{:?}",
        stopped.end
    );
    assert!(stopped.may_have_reached);
    assert_eq!(scene.held.counts(Method::VoiceStop).whole, 1);
    assert_eq!(scene.reach.asked(), 0, "no other connection was asked for");
    assert_eq!(scene.reach.opened(), 0);
    assert_eq!(scene.queued[0].1.counts(Method::VoiceStop).whole, 0);
}

/// A stop that no connection took, not the held one and not the one opened for it, is told as not
/// sent, and one connection is asked for once: a third is not.
#[tokio::test(start_paused = true)]
async fn a_stop_no_connection_took_is_told_as_not_sent_and_one_more_connection_is_asked_for_once() {
    let scene = scene(2);
    let second = scene.queued[0].clone();
    let mut beats = Vec::new();
    for (session, connection) in [(&scene.host.session, &scene.held), (&second.0, &second.1)] {
        connection.script(Method::VoiceControl, [Fate::Park]);
        beats.push(beat(&scene, session));
        connection.until_started(Method::VoiceControl, 1).await;
    }

    let stopped = stop(&scene, Timings::default()).await;

    assert!(
        matches!(stopped.end, HostEnd::NotTold { .. }),
        "{:?}",
        stopped.end
    );
    assert!(
        !stopped.may_have_reached,
        "none of the stop went on either connection"
    );
    assert_eq!(scene.reach.opened(), 1);
    assert_eq!(scene.reach.left(), 1, "a third connection was not taken");
    assert_eq!(scene.held.counts(Method::VoiceStop).whole, 0);
    assert_eq!(second.1.counts(Method::VoiceStop).whole, 0);
    assert_eq!(scene.queued[1].1.counts(Method::VoiceStop).whole, 0);

    scene.held.release_parked();
    second.1.release_parked();
    for beat in beats {
        beat.await.expect("the heartbeat's task ends");
    }
}

/// A stop that goes first on a connection opened for it, because the one the call holds can write
/// no more, and of which none went there, is told as not sent, and no further connection is asked
/// for: the one more attempt is kept for a stop that was offered to the connection the call holds.
#[tokio::test(start_paused = true)]
async fn a_stop_none_of_which_went_on_the_connection_opened_for_it_is_not_sent_again() {
    let scene = scene(2);
    let (first, first_connection) = scene.queued[0].clone();
    first_connection.script(Method::VoiceControl, [Fate::Park]);
    let heartbeat = beat(&scene, &first);
    first_connection
        .until_started(Method::VoiceControl, 1)
        .await;
    scene.held.close();

    let stopped = stop(&scene, Timings::default()).await;

    assert!(
        matches!(stopped.end, HostEnd::NotTold { .. }),
        "{:?}",
        stopped.end
    );
    assert!(
        !stopped.may_have_reached,
        "none of the stop went on the connection opened for it"
    );
    assert_eq!(scene.reach.asked(), 1, "one connection was asked for");
    assert_eq!(scene.reach.opened(), 1);
    assert_eq!(scene.reach.left(), 1, "a second connection was not taken");
    assert_eq!(scene.held.counts(Method::VoiceStop).started, 0);
    assert_eq!(first_connection.counts(Method::VoiceStop).started, 1);
    assert_eq!(first_connection.counts(Method::VoiceStop).whole, 0);
    assert_eq!(scene.queued[1].1.counts(Method::VoiceStop).started, 0);

    first_connection.release_parked();
    heartbeat.await.expect("the heartbeat's task ends");
}
