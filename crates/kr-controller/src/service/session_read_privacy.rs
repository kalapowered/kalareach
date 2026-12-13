//! Session reads held across a privacy change.

use super::{
    Arc, ControlFrame, Controller, Duration, Method, MethodVersion, Outcome, ParamsValue, Request,
    RequestId, Scripted, SessionId, SessionReadParams, SessionReadResult, SessionState, Silent,
    U64, close, described, fake, read, record_worker, serve_scripted,
};
use crate::attention::tests::owner_connection;
use kr_protocol::frame::StreamKind;
use kr_protocol::privacy::{PrivacyCompletion, PrivacyGenerationAck};
use kr_protocol::session::{SessionListParams, SessionListResult};
use kr_protocol::update::ReleaseName;
use tokio::time::timeout;

const BOUND: Duration = Duration::from_secs(30);
const CURRENT: &str = "0.2.0+bbbbbbbbbbbb";
const PREVIOUS: &str = "0.1.0+aaaaaaaaaaaa";
const SCRIPT: &str = "sample-script.py";

async fn named_worker(release: &str) -> (Silent, Arc<Scripted>) {
    let script = Scripted::new();
    script.show_application(SCRIPT);
    let server = Arc::clone(&script);
    let temp = kr_ipc::testing::TempHost::create();
    let mut options = fake::setup(&temp);
    options.release = CURRENT.to_owned();
    let mut world = fake::fake_world_in(
        temp,
        options,
        None,
        false,
        false,
        move |listener, identity, endpoint| serve_scripted(listener, identity, endpoint, server),
    )
    .await;
    world.worker.release = Some(ReleaseName::new(release).expect("a release"));
    world
        .controller
        .directory
        .lock()
        .await
        .insert(world.worker.clone(), None);
    record_worker(&world).await;
    fake::acknowledged(&world.controller, world.session_id);
    (world, script)
}

fn enable(controller: &Controller, sessions: &[SessionId]) {
    controller
        .privacy
        .enable(sessions, kr_ipc::now_ms(), &|write| write())
        .expect("privacy starts");
    assert!(controller.privacy.state().now().private);
}

fn acknowledge(controller: &Controller, sessions: &[SessionId]) {
    let state = controller.privacy.state().now();
    for &session_id in sessions {
        controller
            .privacy
            .note_answer(&PrivacyGenerationAck {
                session_id,
                generation: U64::new(state.generation.get()),
                enabled: state.private,
                completion: PrivacyCompletion::Complete,
            })
            .expect("the worker completed cleanup");
    }
}

fn cycle(controller: &Controller, sessions: &[SessionId]) {
    let initial = controller.privacy.state().now();
    assert!(!initial.private);
    enable(controller, sessions);
    acknowledge(controller, sessions);
    controller
        .privacy
        .disable(kr_ipc::now_ms(), &|write| write())
        .expect("privacy ends");
    acknowledge(controller, sessions);
    let resumed = controller.privacy.state().now();
    assert!(!resumed.private);
    assert_ne!(initial.generation, resumed.generation);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_list_waiting_for_another_worker_drops_earlier_program_names() {
    let a = named_worker(CURRENT).await;
    let b = named_worker(PREVIOUS).await;
    // The directory visits workers in session order.
    let ((first, one), (second, two)) = if a.0.session_id < b.0.session_id {
        (a, b)
    } else {
        (b, a)
    };
    let controller = &first.controller;
    controller
        .directory
        .lock()
        .await
        .insert(second.worker.clone(), None);
    fake::acknowledged(controller, second.session_id);
    let initial = described(&first, false).await;
    assert_eq!(initial.len(), 2);
    assert!(
        initial
            .iter()
            .all(|row| row.application.as_deref() == Some(SCRIPT))
    );
    let before = one.reads();
    let (arrived, resume) = two.before_read_reply.arm();
    let (rows, ()) = tokio::join!(described(&first, false), async {
        timeout(BOUND, arrived)
            .await
            .expect("the second worker was asked")
            .expect("armed");
        assert_eq!(one.reads(), before + 1);
        assert!(
            controller
                .privacy
                .state()
                .changeable_within(Duration::from_secs(1))
        );
        let sessions = [first.session_id, second.session_id];
        enable(controller, &sessions);
        acknowledge(controller, &sessions);
        resume.send(()).expect("the reply is still pending");
    });
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.state == SessionState::Live));
    assert!(
        rows.iter().all(|row| row.application.is_none()),
        "the delayed list disclosed a program"
    );
    first.serving.abort();
    second.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_read_spanning_a_privacy_cycle_drops_the_old_command_and_name() {
    let (world, script) = named_worker(CURRENT).await;
    let original = read(&world).await.expect("a live session");
    assert_eq!(original.session.application.as_deref(), Some(SCRIPT));
    assert!(original.last_command_block.is_present());
    let (arrived, resume) = script.before_read_reply.arm();
    let (answer, ()) = tokio::join!(read(&world), async {
        timeout(BOUND, arrived)
            .await
            .expect("the worker decided its reply")
            .expect("armed");
        cycle(&world.controller, &[world.session_id]);
        resume.send(()).expect("the reply is still pending");
    });
    let answer = answer.expect("the session remains readable");
    assert_eq!(answer.endpoint, original.endpoint);
    assert_eq!(answer.session.state, SessionState::Live);
    assert!(
        answer.session.application.is_none(),
        "the delayed read disclosed a program"
    );
    assert!(
        !answer.last_command_block.is_present(),
        "the delayed read disclosed a command"
    );
    script.show_application("python");
    assert_eq!(
        read(&world)
            .await
            .expect("a fresh answer")
            .session
            .application
            .as_deref(),
        Some("python")
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_worker_that_stops_after_close_leaves_no_program_in_the_directory() {
    for release in [CURRENT, PREVIOUS] {
        let (world, script) = named_worker(release).await;
        if release == PREVIOUS {
            script.built_before_the_description();
        }
        assert_eq!(
            read(&world)
                .await
                .expect("live")
                .session
                .application
                .as_deref(),
            Some(SCRIPT)
        );
        assert_eq!(close(&world).await.state, SessionState::Closing);
        cycle(&world.controller, &[world.session_id]);
        let (_, go) = script.end_at_next_read();
        drop(go);
        let ending = read(&world).await.expect("closing");
        assert_eq!(ending.session.state, SessionState::Closing);
        assert!(!ending.endpoint.is_present());
        assert!(!ending.last_command_block.is_present());
        let listed = described(&world, false).await;
        assert_eq!(listed, std::slice::from_ref(&ending.session));
        assert!(
            ending.session.application.is_none(),
            "the closing fallback disclosed a program"
        );
        world.serving.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_read_uses_only_a_current_workers_settled_image_name() {
    for release in [CURRENT, PREVIOUS] {
        let (world, script) = named_worker(release).await;
        let sessions = [world.session_id];
        enable(&world.controller, &sessions);
        let pending = read(&world).await.expect("live");
        assert!(
            pending.session.application.is_none(),
            "a pending worker disclosed a program"
        );
        assert!(!pending.last_command_block.is_present());
        acknowledge(&world.controller, &sessions);
        let expected = (release == CURRENT).then_some("python");
        if let Some(image) = expected {
            script.show_application(image);
        }
        let settled = read(&world).await.expect("settled");
        assert_eq!(
            settled.session.application.as_deref(),
            expected,
            "the settled image policy failed"
        );
        assert!(
            !settled.last_command_block.is_present(),
            "a private read disclosed a command"
        );
        assert_eq!(described(&world, false).await, [settled.session]);
        world.serving.abort();
    }
}

async fn owner_reply_held_until_privacy_starts(method: Method, world: &Silent) -> ParamsValue {
    let controller = &world.controller;
    let actor = &world.actor.actor_id;
    let request = Request {
        request_id: RequestId::new(1),
        method: method.into(),
        method_version: MethodVersion::V1,
        params: match method {
            Method::SessionRead => ParamsValue::from_typed(&SessionReadParams {
                session_id: world.session_id,
            }),
            Method::SessionList => ParamsValue::from_typed(&SessionListParams {
                environment_id: kr_protocol::scalars::Nullable::null(),
                include_closed: false,
            }),
            _ => unreachable!(),
        }
        .expect("encodes"),
    };
    let (mut writer, mut reader) = owner_connection(&world._temp, 2).await;
    let start = || enable(controller, &[world.session_id]);
    if Controller::releases(&request) {
        let held = controller.read_released(actor, &request).await;
        start();
        controller
            .attention()
            .write_released_held(&mut writer, StreamKind::Control, held, None)
            .await
            .expect("writes");
    } else {
        let held = controller.read_method(actor, &request, false).await;
        start();
        writer.write_message(&held).await.expect("writes");
    }
    let ControlFrame::Response(response) = timeout(BOUND, reader.read_message::<ControlFrame>())
        .await
        .expect("the owner receives the result")
        .expect("a frame")
    else {
        panic!("a response")
    };
    let Outcome::Ok(value) = response.outcome else {
        panic!("a successful read")
    };
    value
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_read_held_until_privacy_starts_carries_no_program() {
    let (world, _) = named_worker(CURRENT).await;
    let read: SessionReadResult =
        owner_reply_held_until_privacy_starts(Method::SessionRead, &world)
            .await
            .to_typed()
            .expect("a read");
    assert_eq!(read.session.state, SessionState::Live);
    assert!(
        read.session.application.is_none(),
        "the owner write disclosed a program"
    );
    assert!(
        !read.last_command_block.is_present(),
        "the owner write disclosed a command"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_without_a_foreground_name_is_also_withheld_from_a_delayed_read() {
    let world = super::scripted(&Scripted::new()).await;
    let before = read(&world).await.expect("a live read");
    assert!(before.last_command_block.is_present());
    assert!(before.session.application.is_none());
    let held: SessionReadResult =
        owner_reply_held_until_privacy_starts(Method::SessionRead, &world)
            .await
            .to_typed()
            .expect("a read");
    assert!(
        !held.last_command_block.is_present(),
        "a command escaped without a program name"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_list_held_until_privacy_starts_carries_no_program() {
    let (world, _) = named_worker(CURRENT).await;
    let list: SessionListResult =
        owner_reply_held_until_privacy_starts(Method::SessionList, &world)
            .await
            .to_typed()
            .expect("a list");
    assert_eq!(list.sessions.len(), 1);
    assert!(
        list.sessions[0].application.is_none(),
        "the owner list disclosed a program"
    );
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_pin_survives_a_private_session_read() {
    use kr_protocol::describe::{LabelSource, SessionDescribeResult};

    let (world, _) = named_worker(CURRENT).await;
    let controller = &world.controller;
    controller
        .descriptions
        .store()
        .pin(
            &world.session_id,
            &kr_describe::metadata::Title::new("Owner label").expect("a title"),
            world.actor.actor_id.as_str(),
            kr_ipc::now_ms().get(),
        )
        .expect("a pin");
    enable(controller, &[world.session_id]);
    let summary = controller
        .session_summary(world.session_id)
        .await
        .expect("a session");
    let answer = controller
        .session_describe(summary, true)
        .await
        .expect("a description");
    let shown: SessionDescribeResult = controller
        .attention()
        .settled(answer)
        .await
        .to_typed()
        .expect("a title");
    assert_eq!(shown.source, LabelSource::Pinned);
    assert_eq!(shown.title, "Owner label");
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acknowledgement_cannot_clear_a_read_that_started_before_cleanup() {
    let (world, script) = named_worker(CURRENT).await;
    let sessions = [world.session_id];
    enable(&world.controller, &sessions);
    let (arrived, resume) = script.before_read_reply.arm();
    let (answer, ()) = tokio::join!(read(&world), async {
        timeout(BOUND, arrived)
            .await
            .expect("the worker decided its reply")
            .expect("armed");
        acknowledge(&world.controller, &sessions);
        script.show_application("python");
        resume.send(()).expect("the reply is still pending");
    });
    let answer = answer.expect("the session remains readable");
    assert!(
        answer.session.application.is_none(),
        "late acknowledgement released a stale program"
    );
    assert!(!answer.last_command_block.is_present());
    let current = read(&world).await.expect("fresh answer");
    assert_eq!(current.session.application.as_deref(), Some("python"));
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_worker_must_answer_for_the_off_generation_before_it_can_name_a_program() {
    let (world, script) = named_worker(CURRENT).await;
    let controller = &world.controller;
    let sessions = [world.session_id];
    enable(controller, &sessions);
    acknowledge(controller, &sessions);
    controller
        .privacy
        .disable(kr_ipc::now_ms(), &|write| write())
        .expect("privacy ends");
    let pending = read(&world).await.expect("live");
    assert!(
        pending.session.application.is_none(),
        "a previous acknowledgement released a program"
    );
    assert!(!pending.last_command_block.is_present());
    script.show_application("python");
    acknowledge(controller, &sessions);
    let current = read(&world).await.expect("settled");
    assert_eq!(current.session.application.as_deref(), Some("python"));
    assert!(current.last_command_block.is_present());
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_worker_cannot_restore_a_script_after_privacy_ends() {
    let (world, _) = named_worker(PREVIOUS).await;
    cycle(&world.controller, &[world.session_id]);
    let current = read(&world).await.expect("settled");
    assert!(
        current.session.application.is_none(),
        "an earlier build restored a script"
    );
    assert_eq!(current.session.state, SessionState::Live);
    assert_eq!(described(&world, false).await, [current.session]);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_initial_create_keeps_the_session_without_its_foreground_name() {
    use kr_protocol::session::SessionCreateResult;

    let script = Scripted::new();
    script.show_application(SCRIPT);
    let world = super::reported_late(&script).await;
    let controller = &world.controller;
    let reservation = controller
        .registry
        .lock()
        .await
        .reservation_for_session(world.session_id)
        .expect("registry")
        .expect("reservation");
    let mut create =
        crate::service::a_create_that_launches_nothing::create_params(world.environment_id);
    create.presentation = kr_protocol::session::Presentation::Terminal;
    let endpoint = world.worker.endpoint.as_text();
    let mut expected = read(&world).await.expect("read").session;
    assert_eq!(expected.application.take().as_deref(), Some(SCRIPT));
    let value = controller
        .answer_a_created_session(&create, &reservation, endpoint.clone())
        .await
        .expect("create");
    enable(controller, &[world.session_id]);
    let answer: SessionCreateResult = value.to_typed().expect("create response");
    assert!(!answer.deduplicated);
    assert_eq!(answer.endpoint.0, Some(endpoint));
    assert_eq!(
        answer.presentation_error.0,
        Some(
            kr_shell_integration::host::terminal::TerminalUnavailable::NoneAvailable
                .to_protocol_error()
        )
    );
    assert!(
        answer.session.application.is_none(),
        "the initial create disclosed a program"
    );
    assert_eq!(answer.session, expected);
    world.serving.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_create_replay_cannot_keep_a_name_across_a_privacy_change() {
    use kr_protocol::session::SessionCreateResult;

    for full_cycle in [false, true] {
        let script = Scripted::new();
        script.show_application(SCRIPT);
        let world = super::reported_late(&script).await;
        let controller = &world.controller;
        let reservation = controller
            .registry
            .lock()
            .await
            .reservation_for_session(world.session_id)
            .expect("registry")
            .expect("reservation");
        let mut expected = read(&world).await.expect("read").session;
        assert_eq!(expected.application.take().as_deref(), Some(SCRIPT));
        let before = script.reads();
        let held = controller
            .replay_create(&reservation)
            .await
            .respond(RequestId::new(4))
            .copied()
            .into_answer_for_test();
        assert_eq!(script.reads(), before + 1);
        if full_cycle {
            cycle(controller, &[world.session_id]);
        } else {
            enable(controller, &[world.session_id]);
        }
        let (mut writer, mut reader) = owner_connection(&world._temp, 2).await;
        writer.write_message(&held).await.expect("write");
        let ControlFrame::Response(frame) = timeout(BOUND, reader.read_message::<ControlFrame>())
            .await
            .expect("bounded read")
            .expect("response")
        else {
            panic!("expected a response")
        };
        let Outcome::Ok(reply) = frame.outcome else {
            panic!("expected a successful create")
        };
        let answer: SessionCreateResult = reply.to_typed().expect("create result");
        assert!(answer.deduplicated && answer.presentation_error.0.is_none());
        assert_eq!(answer.endpoint.0, Some(world.worker.endpoint.as_text()));
        assert!(
            answer.session.application.is_none(),
            "the owner replay disclosed a program"
        );
        assert_eq!(answer.session, expected);
        world.serving.abort();
    }
}
