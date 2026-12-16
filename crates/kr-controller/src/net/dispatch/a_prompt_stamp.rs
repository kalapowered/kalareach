//! The privacy generation a prompt's markers carry, and how the daemon's start tells the transfer
//! service where privacy mode stands.
//!
//! A prompt that names a draft is stamped with the privacy generation read when it arrived, before
//! any wait it has. Each case changes privacy mode where the prompt is stopped and reads the
//! stamp from the store of prompt markers through a second connection to its own file, so that a
//! generation read later shows as the newer one.

use kr_protocol::envelope::{ControlFrame, Outcome, Response};
use kr_protocol::ids::{ActionId, ActorId, AgentBindingRevision, ApplicationInstanceId, DraftId};
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use rusqlite::{Connection, params};

use super::tests::{
    a_draft_holding_an_attachment, a_local_prompt, a_prompt_naming, prompting_and_viewing,
};
use kr_worker::privacy::PrivacyGeneration;

use crate::privacy::{CutoffSource, Published};
use crate::service::a_close_a_worker_never_answers::{self as fake, Silent};
use crate::service::a_read_that_meets_a_worker_on_its_way_out::{self as scripted, Scripted};

fn side_path(world: &Silent) -> std::path::PathBuf {
    kr_transfer::staging::StagingArea::store_path(&world._temp.environment())
        .with_file_name(kr_transfer::prompt_markers::FILE_NAME)
}

/// The generations the markers of `draft_id` carry, in the order they were given.
pub(super) fn stamps(world: &Silent, draft_id: DraftId) -> Vec<i64> {
    let connection = Connection::open(side_path(world)).expect("opens the store");
    let mut statement = connection
        .prepare("SELECT privacy_generation FROM prompt_markers WHERE draft_id = ?1 ORDER BY seq")
        .expect("prepares");
    statement
        .query_map(params![draft_id.get().as_bytes().to_vec()], |row| {
            row.get(0)
        })
        .expect("reads")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// The stored fence, through a second connection.
fn fence(world: &Silent) -> i64 {
    Connection::open(side_path(world))
        .expect("opens the store")
        .query_row("SELECT through_seq FROM prompt_marker_restart", [], |row| {
            row.get(0)
        })
        .expect("reads the fence")
}

/// Moves privacy mode to `generation` as a change of it does once it is recorded.
fn move_privacy_to(world: &Silent, generation: u64, private: bool) {
    world.controller.privacy.state().set(Published {
        generation: PrivacyGeneration::new(generation),
        private,
        ..Published::default()
    });
}

fn answered_ok(frame: &ControlFrame) -> bool {
    matches!(
        frame,
        ControlFrame::Response(Response {
            outcome: Outcome::Ok(_),
            ..
        })
    )
}

fn local_actor() -> ActorId {
    ActorId::new("local:test").expect("a principal")
}

/// A prompt a paired device makes carries the generation read when it arrived, whatever privacy
/// mode does before the device's registration, at the worker's link or just before the record:
/// with no change it carries the generation in force, and a prompt made while privacy mode is on
/// carries the private one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_paired_prompt_carries_the_privacy_generation_read_when_it_arrived() {
    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let connection =
        super::RemoteConnection::for_test(controller, prompting_and_viewing(controller, 41));
    let actor = connection.device.principal();
    move_privacy_to(&world, 2, false);

    // The control: nothing changes while the prompt is made.
    let control = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "a.bin");
    let answer = connection
        .answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
            &world,
            &connection,
            Method::AgentPromptSubmit,
            1,
            control,
        ))))
        .await
        .expect("the prompt is answered");
    assert!(answered_ok(answer.frame()), "{:?}", answer.frame());
    assert_eq!(stamps(&world, control), [2], "the generation in force");

    // Privacy mode is turned on once the prompt holds the worker's link.
    let linked = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "b.bin");
    let (arrived, release) = controller.pause_after_the_link();
    let answering = connection.answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
        &world,
        &connection,
        Method::AgentPromptSubmit,
        2,
        linked,
    ))));
    tokio::pin!(answering);
    tokio::select! {
        _ = &mut answering => panic!("the prompt was stopped at the worker's link"),
        reached = arrived => reached.expect("the prompt reaches the place it is stopped at"),
    }
    move_privacy_to(&world, 3, true);
    release.send(()).expect("the prompt goes on");
    let answer = answering.await.expect("the prompt is answered");
    assert!(answered_ok(answer.frame()), "{:?}", answer.frame());
    assert_eq!(
        stamps(&world, linked),
        [2],
        "a change at the worker's link leaves the older generation"
    );

    // A prompt made while privacy mode is on carries the private generation, and a change that
    // lands just before its record, turning privacy mode off, does not move it.
    let recorded = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "c.bin");
    let (arrived, release) = controller.transfer().pause_before_the_record();
    let answering = connection.answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
        &world,
        &connection,
        Method::AgentPromptSubmit,
        3,
        recorded,
    ))));
    tokio::pin!(answering);
    tokio::select! {
        _ = &mut answering => panic!("the prompt was stopped before its record"),
        reached = arrived => reached.expect("the prompt reaches the place it is stopped at"),
    }
    move_privacy_to(&world, 4, false);
    release.send(()).expect("the prompt goes on");
    let answer = answering.await.expect("the prompt is answered");
    assert!(answered_ok(answer.frame()), "{:?}", answer.frame());
    assert_eq!(
        stamps(&world, recorded),
        [3],
        "the private generation, and a change just before the record leaves it"
    );

    // Privacy mode is turned on once the prompt has read its generation, before the device's
    // registration is asked: the read comes first.
    let registered =
        a_draft_holding_an_attachment(controller, world.environment_id, &actor, "d.bin");
    let (arrived, release) = controller.pause_after_the_stamp();
    let answering = connection.answer_now(ControlFrame::Mutation(Box::new(a_prompt_naming(
        &world,
        &connection,
        Method::AgentPromptSubmit,
        4,
        registered,
    ))));
    tokio::pin!(answering);
    tokio::select! {
        _ = &mut answering => panic!("the prompt was stopped after its generation was read"),
        reached = arrived => reached.expect("the prompt reaches the place it is stopped at"),
    }
    move_privacy_to(&world, 5, true);
    release.send(()).expect("the prompt goes on");
    let answer = answering.await.expect("the prompt is answered");
    assert!(answered_ok(answer.frame()), "{:?}", answer.frame());
    assert_eq!(
        stamps(&world, registered),
        [4],
        "a change before the registration leaves the generation read first"
    );
    world.serving.abort();
}

/// A prompt a caller at this machine makes carries the generation read when it arrived, whatever
/// privacy mode does before its record: while it waits for the worker's link, while the worker is
/// asked whether it holds a receipt, and just before the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_prompt_carries_the_privacy_generation_read_when_it_arrived() {
    let script = Scripted::new();
    script.accepts_prompts(true);
    let world = scripted::scripted(&script).await;
    let controller = &world.controller;
    let admission = fake::admission(controller, world.accepted).await;
    let actor = local_actor();
    move_privacy_to(&world, 2, false);

    let prompt_of = |draft_id: DraftId| {
        let mutation = a_local_prompt(
            &world,
            &admission,
            ActionId::new(kr_ipc::new_uuid()),
            Nullable::some(draft_id),
            Nullable::null(),
        );
        let controller = std::sync::Arc::clone(&world.controller);
        let actor = actor.clone();
        let connection_id = admission.connection_id;
        tokio::spawn(async move {
            controller
                .perform(&actor, connection_id, None, mutation)
                .await
        })
    };

    // The control: nothing changes while the prompt is made.
    let control = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "a.bin");
    let answer = prompt_of(control).await.expect("the prompt is answered");
    assert!(answered_ok(&answer), "{answer:?}");
    assert_eq!(stamps(&world, control), [2], "the generation in force");

    // Just before the record.
    let recorded = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "b.bin");
    let (arrived, release) = controller.transfer().pause_before_the_record();
    let prompting = prompt_of(recorded);
    arrived.await.expect("the prompt reaches its record");
    move_privacy_to(&world, 3, true);
    release.send(()).expect("the prompt goes on");
    let answer = prompting.await.expect("the prompt is answered");
    assert!(answered_ok(&answer), "{answer:?}");
    assert_eq!(
        stamps(&world, recorded),
        [2],
        "a change just before the record leaves the older generation"
    );

    // While the prompt waits for the worker's link, which another exchange holds.
    let waiting = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "c.bin");
    let mut held = controller
        .worker_client(&world.worker)
        .await
        .expect("the daemon's own link");
    let prompting = prompt_of(waiting);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
    while controller
        .connections
        .lock()
        .await
        .get(&world.session_id)
        .map(std::sync::Arc::strong_count)
        != Some(3)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the prompt did not queue for the worker's link"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    move_privacy_to(&world, 4, false);
    held.give_back();
    drop(held);
    let answer = prompting.await.expect("the prompt is answered");
    assert!(answered_ok(&answer), "{answer:?}");
    assert_eq!(
        stamps(&world, waiting),
        [3],
        "a change while the prompt waits for the link leaves the generation it arrived under, the private one"
    );

    // While the worker is asked whether it holds a receipt for the action.
    let probed = a_draft_holding_an_attachment(controller, world.environment_id, &actor, "d.bin");
    let (arrived, release) = script.hold_the_next_probe();
    let prompting = prompt_of(probed);
    arrived.await.expect("the probe reaches the worker");
    move_privacy_to(&world, 5, true);
    release.send(()).expect("the worker answers");
    let answer = prompting.await.expect("the prompt is answered");
    assert!(answered_ok(&answer), "{answer:?}");
    assert_eq!(
        stamps(&world, probed),
        [4],
        "a change while the worker is asked for its receipt leaves the older generation"
    );
    world.serving.abort();
}

/// What the module tells the transfer service of the start: a reading above generation nought
/// whose moment the record cannot vouch for puts the markers the store holds at its open behind
/// the fence; a reading that is vouched for, or is at generation nought, raises nothing. The
/// marker carries generation nought, so that no reading is below it and only the reading's own
/// kind decides. The fence is read from the store's own file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_reading_is_restart_bound_only_above_generation_nought_with_no_vouched_moment() {
    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let actor = local_actor();
    let draft_id =
        a_draft_holding_an_attachment(&world.controller, world.environment_id, &actor, "a.bin");
    world
        .controller
        .transfer()
        .service()
        .record_prompt(
            &actor,
            draft_id,
            world
                .controller
                .transfer()
                .service()
                .draft(&actor, draft_id)
                .expect("reads the draft")
                .revision,
            world.session_id,
            ApplicationInstanceId::new(kr_ipc::new_uuid()),
            AgentBindingRevision::new(1),
            0,
            &kr_transfer::service::Admission::none(),
        )
        .expect("records the prompt");
    // The daemon is replaced, so that the store is opened over the marker.
    let world = scripted::restarted(world).await;
    assert_eq!(stamps(&world, draft_id), [0]);
    assert_eq!(
        fence(&world),
        0,
        "the start over a new record raised nothing"
    );

    let module = world.controller.transfer();
    for (generation, source, raised) in [
        (0, CutoffSource::Restart, 0),
        (2, CutoffSource::PrivacyChange, 0),
        (2, CutoffSource::Restart, 1),
    ] {
        module
            .note_restart(Published {
                generation: PrivacyGeneration::new(generation),
                since_source: source,
                ..Published::default()
            })
            .expect("the service is told");
        assert_eq!(
            fence(&world),
            raised,
            "generation {generation}, {source:?}: the fence stands at {raised}"
        );
    }
    world.serving.abort();
}

/// The daemon tells the transfer service how it started before it serves anything: a start over a
/// privacy record that restores generation 2 with no moment it can vouch for raises the fence over
/// the marker the store holds, with no read made; a start over a new record raises nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_bound_daemon_start_raises_the_fence_over_the_markers_it_finds() {
    let script = Scripted::new();
    let world = scripted::scripted(&script).await;
    let actor = local_actor();
    let draft_id =
        a_draft_holding_an_attachment(&world.controller, world.environment_id, &actor, "a.bin");
    world
        .controller
        .transfer()
        .service()
        .record_prompt(
            &actor,
            draft_id,
            world
                .controller
                .transfer()
                .service()
                .draft(&actor, draft_id)
                .expect("reads the draft")
                .revision,
            world.session_id,
            ApplicationInstanceId::new(kr_ipc::new_uuid()),
            AgentBindingRevision::new(1),
            0,
            &kr_transfer::service::Admission::none(),
        )
        .expect("records the prompt");
    assert_eq!(fence(&world), 0);

    // A start over a record that has never changed raises nothing.
    let world = scripted::restarted(world).await;
    assert_eq!(
        fence(&world),
        0,
        "a start at generation nought raises nothing"
    );

    // The record is put back at generation 2 with no valid moment, and the daemon starts again.
    Connection::open(
        world
            ._temp
            .environment()
            .state_dir()
            .join(crate::privacy::PRIVACY_RECORD),
    )
    .expect("opens the privacy record")
    .execute_batch(
        "UPDATE privacy_record SET generation = 2, enabled = 0,
                effective_at_ms = NULL, effective_generation = NULL WHERE id = 0",
    )
    .expect("restores generation 2 with no moment");
    let world = scripted::restarted(world).await;
    assert_eq!(
        world.controller.privacy.state().now().since_source,
        CutoffSource::Restart,
        "the start could not vouch for the moment"
    );
    assert_eq!(
        fence(&world),
        1,
        "the start raised the fence over the marker before it served anything"
    );
    assert_eq!(stamps(&world, draft_id), [0], "the marker is still there");
    world.serving.abort();
}
