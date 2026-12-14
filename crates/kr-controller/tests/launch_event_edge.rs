//! A launch surface event on its way from a worker to a paired device, through the daemon.
//!
//! One real daemon on the loopback network and one managed worker it adopts. The device watches the
//! session's stream; the worker changes what the launch view reads by giving the input to a second
//! connection, which it sends the device as an event. The host's ceiling is then narrowed to leave
//! out the right that `events.subscribe` needs, which leaves the device's grant valid.

mod net_support;

use std::time::Duration;

use kr_crypto::keys::DeviceKeys;
use kr_ipc::client::LocalClient;
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult,
};
use kr_protocol::envelope::ControlFrame;
use kr_protocol::hostinfo::configuration::Change;
use kr_protocol::ids::{ActionId, AttachmentId, SessionId};
use kr_protocol::input::InputAcquireParams;
use kr_protocol::method::Method;
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::rights::ActionRight;
use kr_protocol::root::{LAUNCH_SURFACE_CHANGED_EVENT, LaunchInput, LaunchSurfaceChanged};
use kr_protocol::scalars::{Nullable, TimestampMs};
use kr_protocol::session::{Dimensions, SessionOpenParams};

use net_support::worker::{Adopted, Worker};
use net_support::{Device, Host, RawDevice, on_the_session, pair_with, proposal};

/// How long a test waits for a step that the daemon or the worker takes.
const PATIENCE: Duration = Duration::from_secs(30);

/// How long a device is read for after a change, to see that nothing more is sent to it.
const QUIET: Duration = Duration::from_secs(3);

/// A last resort that only ends a stalled run, long because a loaded runner is slow.
const LAST_RESORT: Duration = Duration::from_secs(180);

/// Parameters of a method that takes none.
#[derive(serde::Serialize)]
struct NoParams {}

/// Waits for `step` for at most [`LAST_RESORT`]. A step that has not ended by then fails the case
/// with `what`, the state the case was waiting for.
async fn within<T>(what: &str, step: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(LAST_RESORT, step)
        .await
        .unwrap_or_else(|_| panic!("{what}"))
}

/// Waits until the worker's reader is at its prompt, which a managed session needs before any hold
/// of the input.
async fn at_the_prompt(worker: &Worker) {
    tokio::time::timeout(PATIENCE, async {
        worker
            .reader()
            .await
            .enters_the_prompt()
            .await
            .expect("the reader enters the prompt");
    })
    .await
    .expect("the worker handled the prompt");
}

/// A device paired under `session.view` and `terminal.input` with the live screen, connected, its
/// session opened, its terminal attached, and the attachment's output stream subscribed.
async fn a_device_that_watches(adopted: &Adopted, session_id: SessionId) -> (Device, RawDevice) {
    let device = Device::create().await;
    let mut grant = proposal(&[ActionRight::SessionView, ActionRight::TerminalInput]);
    grant.history.lower_bound_ms = Nullable::some(TimestampMs::new(0));
    let record = pair_with(&adopted.host, &device, &adopted.owner, grant).await;
    // The answer to the subscription can follow the first frames of its stream, the launch event
    // among them, so the calls of this setup keep what they pass over for the wait for that event.
    let connection = RawDevice::connect(&adopted.host, &device, &record)
        .await
        .keeping_what_a_wait_passes_over();
    connection
        .read(
            Method::SessionOpen,
            &SessionOpenParams {
                session_id: Nullable::some(session_id),
                grant_id: Nullable::null(),
            },
        )
        .await
        .expect("the session opens");
    let attached: SessionAttachResult = connection
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(&adopted.host, session_id),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested: [AttachmentCapability::ObserveTerminal]
                    .into_iter()
                    .collect(),
            },
        )
        .await
        .expect("the device attaches")
        .to_typed()
        .expect("an attachment");
    connection
        .read(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id,
                attachment_id: attached.attachment.attachment_id,
                streams: [EventStream::Output].into_iter().collect(),
                from_cursor: Nullable::null(),
            },
        )
        .await
        .expect("the device subscribes");
    (device, connection)
}

/// Reads `connection` until a launch event that `wanted` accepts arrives. `what` is what the case
/// says when none does.
async fn launch_event_where(
    connection: &RawDevice,
    wanted: impl Fn(&LaunchSurfaceChanged) -> bool,
    what: &str,
) -> LaunchSurfaceChanged {
    let deadline = tokio::time::Instant::now() + PATIENCE;
    loop {
        let frame = connection
            .next_frame(deadline.saturating_duration_since(tokio::time::Instant::now()))
            .await
            .unwrap_or_else(|| panic!("{what}"));
        let ControlFrame::Notification(notification) = frame else {
            continue;
        };
        if notification.event_type.as_str() == LAUNCH_SURFACE_CHANGED_EVENT {
            let event: LaunchSurfaceChanged = notification
                .payload
                .to_typed()
                .expect("a launch event decodes");
            if wanted(&event) {
                return event;
            }
        }
    }
}

/// The worker changes what the launch view reads: a second connection, on the worker's own socket,
/// attaches a terminal and takes the input. Nothing of this is written to a device's connection
/// but the event the change sends. The connection is returned, because the lease ends with it.
async fn the_worker_changes_its_view(adopted: &Adopted) -> (LocalClient, AttachmentId) {
    let worker = &adopted.workers[0];
    let session_id = worker.session_id;
    let mut local = worker.client().await;
    let attached: SessionAttachResult = local
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(&adopted.host, session_id),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(Dimensions::new(80, 24)),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested: [
                    AttachmentCapability::ObserveTerminal,
                    AttachmentCapability::Input,
                ]
                .into_iter()
                .collect(),
            },
        )
        .await
        .expect("reaches the worker")
        .expect("attaches")
        .to_typed()
        .expect("an attachment");
    let attachment_id = attached.attachment.attachment_id;
    // The lease asks the reader for a fence, which the reader proves while the acquire is waited for.
    let acquire = InputAcquireParams {
        session_id,
        attachment_id,
        expected_epoch: Nullable::null(),
    };
    let (acquired, _) = tokio::join!(
        local.mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            on_the_session(&adopted.host, session_id),
            &acquire,
        ),
        async {
            tokio::time::timeout(PATIENCE, async {
                worker.reader().await.proves_a_fence().await
            })
            .await
            .expect("the worker asked for a fence")
            .expect("the reader answers")
        }
    );
    acquired
        .expect("reaches the worker")
        .expect("the lease is taken");
    (local, attachment_id)
}

/// The host's ceiling, narrowed to `terminal.input`: it leaves out `session.view`, which
/// `events.subscribe` needs and the device's grant still carries.
async fn the_ceiling_leaves_out_the_subscribe_right(adopted: &Adopted) {
    adopted
        .host
        .controller()
        .apply_configuration(&Change::GrantRights(Some(vec![
            ActionRight::TerminalInput.as_str().to_owned(),
        ])))
        .await
        .expect("the ceiling that leaves out the subscribe right is accepted");
}

/// A launch event that the daemon holds for a device when the host's ceiling removes the right its
/// stream needs is refused, and the device is sent nothing more.
///
/// The event is held in the relay's write after the feed is read, with the device idle so
/// that it is the one write waiting. The ceiling change is accepted while it waits. The case does not
/// claim that the relay's check alone refuses the write: the daemon may end the connection first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_host_ceiling_that_removes_the_subscribe_right_refuses_a_queued_write_and_ends_the_connection()
 {
    let adopted = within(
        "the daemon did not adopt its managed worker",
        Adopted::start_managed(),
    )
    .await;
    let worker = &adopted.workers[0];
    at_the_prompt(worker).await;
    let (_device, watcher) = within(
        "the device did not pair, open its session and subscribe to its output",
        a_device_that_watches(&adopted, worker.session_id),
    )
    .await;
    launch_event_where(
        &watcher,
        |event| event.input == LaunchInput::Free,
        "the device was sent no launch event after its first frame",
    )
    .await;

    let (arrived, go) = adopted.host.controller().pause_after_the_feed_is_read();
    let holder = within(
        "the worker did not hand the input to a second connection",
        the_worker_changes_its_view(&adopted),
    )
    .await;
    tokio::task::spawn_blocking(move || arrived.recv_timeout(PATIENCE))
        .await
        .expect("the wait ends")
        .expect("no write waited in the relay after the worker changed its view");
    within(
        "the ceiling that leaves out the subscribe right was not accepted",
        the_ceiling_leaves_out_the_subscribe_right(&adopted),
    )
    .await;
    go.send(()).expect("the write waits");

    while let Some(frame) = watcher.next_frame(QUIET).await {
        if let ControlFrame::Notification(notification) = frame {
            assert_ne!(
                notification.event_type.as_str(),
                LAUNCH_SURFACE_CHANGED_EVENT,
                "a launch event reached the device after the ceiling removed the right its stream needs: {notification:?}"
            );
        }
    }
    let waiting = tokio::time::Instant::now();
    while watcher.close_reason().is_none() {
        assert!(
            waiting.elapsed() < PATIENCE,
            "the device's connection did not end after the ceiling removed the right its stream needs"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(holder);
    within("the daemon did not stop", adopted.stop()).await;
}

/// After the host's ceiling removes the right a device's stream needs, a change of the worker's view
/// sends the device no event.
///
/// Nothing is queued when the ceiling changes. Either the connection is already ended or the
/// delivery is refused; the case allows both.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn after_a_host_ceiling_removes_the_subscribe_right_no_event_reaches_the_device() {
    let adopted = within(
        "the daemon did not adopt its managed worker",
        Adopted::start_managed(),
    )
    .await;
    let worker = &adopted.workers[0];
    at_the_prompt(worker).await;
    let (_device, watcher) = within(
        "the device did not pair, open its session and subscribe to its output",
        a_device_that_watches(&adopted, worker.session_id),
    )
    .await;
    launch_event_where(
        &watcher,
        |event| event.input == LaunchInput::Free,
        "the device was sent no launch event after its first frame",
    )
    .await;

    within(
        "the ceiling that leaves out the subscribe right was not accepted",
        the_ceiling_leaves_out_the_subscribe_right(&adopted),
    )
    .await;
    let holder = within(
        "the worker did not hand the input to a second connection",
        the_worker_changes_its_view(&adopted),
    )
    .await;

    while let Some(frame) = watcher.next_frame(QUIET).await {
        if let ControlFrame::Notification(notification) = frame {
            assert_ne!(
                notification.event_type.as_str(),
                LAUNCH_SURFACE_CHANGED_EVENT,
                "a launch event reached the device after the ceiling removed the right its stream needs: {notification:?}"
            );
        }
    }
    drop(holder);
    within("the daemon did not stop", adopted.stop()).await;
}

/// A frame the host sends before the answer to a read, which that read passes over, is given back to
/// a connection that keeps what its waits pass over.
///
/// The host serves a connection's reads in the order it receives them, so its answer to the first
/// read is on the control stream before its answer to the second. The second read, which waits
/// for its own answer, passes over the first's: the answer to a subscription can follow the first
/// frames of the stream it begins in the same way, and a device that watches for one of them would
/// otherwise wait for a frame that was already read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_for_an_answer_keeps_the_frame_it_passed_over_when_the_connection_keeps_them() {
    let owner = DeviceKeys::generate().expect("owner keys");
    let host = within("the daemon did not start", Host::start(&owner)).await;
    let device = Device::create().await;
    let record = pair_with(
        &host,
        &device,
        &owner,
        proposal(&[ActionRight::SessionView]),
    )
    .await;
    let connection = RawDevice::connect(&host, &device, &record)
        .await
        .keeping_what_a_wait_passes_over();

    let first = connection.submit_read(Method::HostInfo, &NoParams {}).await;
    connection
        .read(Method::HostInfo, &NoParams {})
        .await
        .expect("the second read is answered");
    let (answered, _) = connection.next_answer(PATIENCE).await.expect(
        "the answer to the first read was not given back after the second read passed it over",
    );
    assert_eq!(
        answered, first,
        "the frame given back is the answer to the first read"
    );
    within("the daemon did not stop", host.stop()).await;
}
