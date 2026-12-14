//! Exercise the view's paired writes at a blocked first byte and after a prefix.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kr_client::transport::{
    ControlTransport, DeviceEnd, SendOutcome, StreamOpener, TransportFuture,
};
use kr_protocol::hello::{ActionWindow, ReceiveLimits};
use kr_protocol::ids::{
    ActionWindowId, AttachmentId, AttachmentOrdinal, BootEpoch, ConnectionId, EnvironmentId,
    SessionEpoch,
};
use kr_protocol::scalars::{DurationMs, TimestampMs};
use tokio::sync::{Notify, oneshot};
use tokio::time::{Duration, Instant, timeout};

use super::*;
use crate::terminal::screen::ControlState;

mod viewport;

static FOREGROUND: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug)]
struct Writer {
    control: Arc<std::sync::Mutex<crate::terminal::Requested>>,
    prefix: bool,
    incoming: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<ControlFrame>>,
    deliver: tokio::sync::mpsc::UnboundedSender<ControlFrame>,
    waiting: Notify,
    resume: Notify,
    bytes: std::sync::Mutex<Vec<u8>>,
    writes: AtomicUsize,
    ordered: std::sync::Mutex<Vec<ControlFrame>>,
    detaches: AtomicUsize,
    closed: AtomicBool,
    refuse: AtomicBool,
    fault: AtomicBool,
    expire: AtomicBool,
    race: AtomicBool,
    advanced: AtomicBool,
}

impl Writer {
    async fn write(
        &self,
        frame: &ControlFrame,
        wanted: &(dyn Fn() -> bool + Send + Sync),
    ) -> SendOutcome {
        match frame {
            ControlFrame::Mutation(call) => assert!(matches!(
                call.method.method(),
                Some(Method::InputAcquire | Method::ShellLaunch | Method::AttachmentViewport)
            )),
            ControlFrame::Request(call) => {
                assert!(matches!(
                    call.method.method(),
                    Some(Method::EventsSnapshot | Method::ShellLaunchSurface | Method::SessionRead)
                ))
            }
            _ => panic!("unexpected control frame"),
        }
        assert!(
            wanted(),
            "the generation must be current when transmission begins"
        );
        let encoded = kr_cbor::to_canonical_vec(frame).unwrap();
        let split = usize::from(self.prefix);
        self.bytes
            .lock()
            .unwrap()
            .extend_from_slice(&encoded[..split]);
        if self.writes.load(Ordering::SeqCst) == 0 {
            self.waiting.notify_one();
            let room = self.resume.notified();
            tokio::pin!(room);
            std::future::poll_fn(|cx| {
                if wanted() {
                    room.as_mut().poll(cx)
                } else {
                    std::task::Poll::Ready(())
                }
            })
            .await;
        }
        if !wanted() {
            if self.prefix {
                self.close();
                return SendOutcome::PartWent;
            }
            return SendOutcome::NoneWent;
        }
        // A second thread tries to advance the actual generation in the
        // interval after admission but before the writer takes these bytes.
        if self.race.load(Ordering::SeqCst) {
            assert!(
                self.control.try_lock().is_err(),
                "control could change after admission"
            );
            let advanced = std::thread::spawn(crate::launch::try_pause_shortcuts_for_test)
                .join()
                .expect("pause thread");
            self.advanced.store(advanced, Ordering::SeqCst);
        }
        self.bytes
            .lock()
            .unwrap()
            .extend_from_slice(&encoded[split..]);
        if matches!(frame, ControlFrame::Mutation(call) if call.method.method() == Some(Method::AttachmentViewport))
        {
            self.ordered.lock().unwrap().push(frame.clone());
        }
        self.writes.fetch_add(1, Ordering::SeqCst);
        SendOutcome::Whole
    }

    async fn pause(&self) {
        self.waiting.notified().await;
        crate::launch::pause_shortcuts_for_test();
        self.resume.notify_one();
    }
}

impl ControlTransport for Writer {
    fn connection_id(&self) -> ConnectionId {
        ConnectionId::new(kr_protocol::scalars::Uuid::from_bytes([7; 16]))
    }
    fn limits(&self) -> ReceiveLimits {
        ReceiveLimits::default()
    }
    fn initial_action_window(&self) -> ActionWindow {
        ActionWindow {
            action_window_id: ActionWindowId::new("window-1").unwrap(),
            connection_id: self.connection_id(),
            boot_epoch: BootEpoch::new(1),
            issued_at_ms: TimestampMs::new(1),
            valid_for_ms: DurationMs::new(60_000),
        }
    }
    fn ended_by_this_device(&self) -> Option<DeviceEnd> {
        None
    }
    fn send<'a>(&'a self, frame: &'a ControlFrame) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            if matches!(frame, ControlFrame::Mutation(call) if call.method.method() == Some(Method::SessionDetach))
            {
                self.detaches.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
            if matches!(frame, ControlFrame::Request(call) if call.method.method()==Some(Method::InputWrite))
                || matches!(frame, ControlFrame::Mutation(call) if call.method.method()==Some(Method::InputRelease))
            {
                self.ordered.lock().unwrap().push(frame.clone());
                return Ok(());
            }
            self.write(frame, &|| true).await;
            Ok(())
        })
    }
    fn send_before<'a>(
        &'a self,
        frame: &'a ControlFrame,
        not_after: Instant,
        wanted: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> TransportFuture<'a, SendOutcome> {
        Box::pin(async move {
            let ttl = Duration::from_millis(match frame {
                ControlFrame::Mutation(call) => call.requested_ttl_ms.get(),
                ControlFrame::Request(call)
                    if matches!(
                        call.method.method(),
                        Some(
                            Method::EventsSnapshot
                                | Method::ShellLaunchSurface
                                | Method::SessionRead
                        )
                    ) =>
                {
                    kr_protocol::limits::DEFAULT_MUTATION_TTL.get()
                }
                _ => panic!("unexpected control frame"),
            });
            assert!(not_after > Instant::now() && not_after <= Instant::now() + ttl);
            if self.fault.load(Ordering::SeqCst) {
                return Err(kr_client::ClientError::ConnectionEnded);
            }
            if self.expire.load(Ordering::SeqCst) {
                assert_eq!(not_after, Instant::now() + ttl);
                tokio::time::sleep_until(not_after).await;
                return Ok(SendOutcome::NoneWent);
            }
            if self.refuse.load(Ordering::SeqCst) {
                self.waiting.notify_one();
                self.resume.notified().await;
                return Ok(SendOutcome::NoneWent);
            }
            Ok(self.write(frame, wanted).await)
        })
    }
    fn claim_receiver(&self) -> kr_client::error::Result<()> {
        Ok(())
    }
    fn recv(&self) -> TransportFuture<'_, Option<ControlFrame>> {
        Box::pin(async move { Ok(self.incoming.lock().await.recv().await) })
    }
    fn stream_opener(&self) -> Option<Arc<dyn StreamOpener>> {
        None
    }
    fn revoke_streams(&self) {}
    fn host_states_placement_reading(&self) -> bool {
        false
    }
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

fn paired(prefix: bool) -> (View, Arc<Writer>) {
    let (deliver, incoming) = tokio::sync::mpsc::unbounded_channel();
    let writer = Arc::new(Writer {
        incoming: tokio::sync::Mutex::new(incoming),
        deliver,
        control: Arc::default(),
        prefix,
        waiting: Notify::new(),
        resume: Notify::new(),
        bytes: Default::default(),
        writes: AtomicUsize::new(0),
        ordered: Default::default(),
        detaches: AtomicUsize::new(0),
        closed: AtomicBool::new(false),
        refuse: AtomicBool::new(false),
        fault: AtomicBool::new(false),
        expire: AtomicBool::new(false),
        race: AtomicBool::new(false),
        advanced: AtomicBool::new(false),
    });
    let size = Dimensions::new(80, 24);
    let session_id = SessionId::new(kr_ipc::new_uuid());
    let view = View {
        control: Arc::clone(&writer.control),
        wire: Wire::Paired(
            Paired::over(crate::places::placed_for_test(writer.clone()), None).unwrap(),
        ),
        target: ActionTarget {
            environment_id: EnvironmentId::new(kr_ipc::new_uuid()),
            session_id: Nullable::some(session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        },
        session_id,
        attachment: AttachmentSummary {
            attachment_id: AttachmentId::new(kr_ipc::new_uuid()),
            ordinal: AttachmentOrdinal::new(1),
            mode: AttachMode::Terminal,
            claim_geometry: false,
            dimensions: Nullable::some(size),
            presentation: Nullable::null(),
            presentation_reason: None,
            terminal_profile_id: Nullable::some(PROFILE.to_owned()),
            granted: CanonicalSet::new(),
            attached_at_ms: TimestampMs::new(1),
        },
        projection: Projection::new(),
        next_request: 10,
        window: WindowReports::new(size, None),
        lease: Lease::default(),
        resubscription: None,
        serves_launch_surface: None,
        launch_reads: BTreeMap::new(),
        launches: BTreeMap::new(),
        replaced_stream: false,
        recoveries: 0,
        showing: false,
        held: false,
        note: None,
        drawn: None,
        told: 0,
        last: None,
        publish: Arc::new(|_| {}),
    };
    (view, writer)
}

fn press(shortcut: bool) -> Press {
    let mut value = serde_json::json!({
        "command":{"arguments":["example"]},
        "expected_prompt_generation":"5",
        "expected_buffer_revision":"2"
    });
    if shortcut {
        value["expected_foreground"] = serde_json::json!(crate::launch::foreground());
        value["shortcut"] = serde_json::json!(1);
        value["expected_contact"] = serde_json::json!(kr_protocol::scalars::Uuid::NIL);
        value["expected_take"] = serde_json::json!(1);
    }
    serde_json::from_value(value).unwrap()
}

fn guard_for(view: &View) -> crate::launch::Shortcut {
    let mut guard = crate::launch::Shortcut::test(crate::launch::foreground());
    if let Some(contact) = &view.control.lock().unwrap().contact {
        guard.contact = contact.during(|id| id.unwrap());
    }
    guard
}

async fn controlled_launch(
    view: &mut View,
    shortcut: bool,
    reply: Reply<ShellLaunchResult>,
) -> Option<Ending> {
    if !view.lease.controls(1) {
        if view.lease.requested() == 0 {
            assert!(view.lease.request(1, true));
        } else {
            assert_eq!(view.lease.requested(), 1);
            assert!(view.lease.expected_epoch().is_some());
        }
        view.lease.sent(Owed::Acquire, RequestId::new(8));
        assert!(view.lease.answered(
            RequestId::new(8),
            crate::terminal::input::tests::acquired(5)
        ));
    }
    let mut action = press(shortcut);
    if shortcut {
        action.shortcut = Some((guard_for(view), 1));
    }
    view.launch(action, reply).await
}

fn prepare_acquire(view: &mut View) {
    let number = view.lease.requested() + 1;
    assert!(view.lease.request_if_free(number, guard_for(view)));
    let id = RequestId::new(9);
    view.lease.sent(Owed::ReadLease, id);
    view.lease
        .answered(id, crate::terminal::input::tests::snapshot(4, false));
    assert!(view.lease.expected_epoch().is_some());
}

async fn acquire(prefix: bool, shortcut: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(prefix);
    let (publish, mut states) = tokio::sync::mpsc::unbounded_channel();
    view.publish = Arc::new(move |state| publish.send(state).unwrap());
    if shortcut {
        prepare_acquire(&mut view);
    } else {
        assert!(view.lease.request(1, true));
    }
    let (ending, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.dispatch(), writer.pause())
    })
    .await
    .expect("acquire blocked");
    assert_eq!(
        writer.writes.load(Ordering::SeqCst),
        usize::from(!shortcut),
        "unexpected acquire delivery"
    );
    if shortcut {
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
    }
    assert_eq!(writer.is_closed(), shortcut && prefix);
    assert_eq!(ending.is_some(), shortcut && prefix);
    if shortcut && !prefix {
        assert_eq!(view.lease.control().state, ControlState::Watching);
        let TerminalViewState::Waiting { control, .. } =
            states.try_recv().expect("cancellation was not published")
        else {
            panic!("wrong page state")
        };
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(
            control.ended.as_deref(),
            Some("Start cancelled because the app paused.")
        );
        assert_eq!(
            view.lease.control().ended.as_deref(),
            Some("Start cancelled because the app paused.")
        );
        assert!(view.lease.request(2, true));
        writer.resume.notify_one();
        assert!(view.dispatch().await.is_none());
        assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    }
}

async fn launch(prefix: bool, shortcut: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(prefix);
    let (tx, rx) = oneshot::channel();
    let (ending, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(controlled_launch(&mut view, shortcut, tx), writer.pause())
    })
    .await
    .expect("launch blocked");
    assert_eq!(
        writer.writes.load(Ordering::SeqCst),
        usize::from(!shortcut),
        "unexpected launch delivery"
    );
    if shortcut {
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
    }
    assert_eq!(writer.is_closed(), shortcut && prefix);
    assert_eq!(ending.is_some(), shortcut && prefix);
    if shortcut {
        view.end_launches();
        let error = rx.await.unwrap().expect_err("launch must fail");
        if prefix {
            assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        } else {
            assert_eq!(error.code, ErrorCode::TerminalUnavailable);
            assert_eq!(error.message, "Start cancelled because the app paused.");
            writer.resume.notify_one();
            let (tx, _rx) = oneshot::channel();
            assert!(view.launch(press(false), tx).await.is_none());
            assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
        }
    } else {
        assert_eq!(view.launches.len(), 1);
    }
}

#[tokio::test]
async fn pause_before_acquire() {
    acquire(false, true).await;
}
#[tokio::test]
async fn pause_during_acquire() {
    acquire(true, true).await;
}
#[tokio::test]
async fn pause_before_launch() {
    launch(false, true).await;
}
#[tokio::test]
async fn pause_during_launch() {
    launch(true, true).await;
}
#[tokio::test]
async fn manual_take_still_sends() {
    acquire(true, false).await;
}
#[tokio::test]
async fn manual_launch_still_sends() {
    launch(true, false).await;
}

#[tokio::test]
async fn a_current_shortcut_sends_both_mutations_and_tracks_the_replies() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(true);
    writer.resume.notify_one();
    prepare_acquire(&mut view);
    assert!(view.dispatch().await.is_none());
    let id = RequestId::new(view.next_request);
    assert!(view.lease.owns(id));
    assert!(
        view.lease
            .answered(id, crate::terminal::input::tests::acquired(5))
    );
    assert_eq!(view.lease.control().state, ControlState::Controlling);
    let (reply, _rx) = oneshot::channel();
    assert!(controlled_launch(&mut view, true, reply).await.is_none());
    assert_eq!(writer.writes.load(Ordering::SeqCst), 2);
    assert_eq!(view.launches.len(), 1);
    assert!(!writer.is_closed());
}

#[tokio::test]
async fn an_unsent_launch_is_definite_even_when_the_connection_has_ended() {
    let _serial = FOREGROUND.lock().await;
    for closed in [false, true] {
        let (mut view, writer) = paired(false);
        writer.refuse.store(true, Ordering::SeqCst);
        writer.resume.notify_one();
        if closed {
            writer.close();
        }
        let (tx, rx) = oneshot::channel();
        assert!(
            controlled_launch(&mut view, true, tx).await.is_some(),
            "stopped stream kept the view"
        );
        assert!(view.launches.is_empty());
        let error = rx.await.unwrap().expect_err("no byte went");
        assert_eq!(error.code, ErrorCode::TerminalUnavailable);
        assert!(!error.message.contains("paused"));
        assert!(writer.bytes.lock().unwrap().is_empty());
        view.lease = Lease::default();
        prepare_acquire(&mut view);
        writer.resume.notify_one();
        assert!(
            view.dispatch().await.is_some(),
            "stopped stream kept the acquire"
        );
        assert_eq!(view.lease.control().state, ControlState::Watching);
        assert!(view.lease.owed().is_none());
    }
}

async fn between_check_and_write(prefix: bool, launch: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(prefix);
    writer.race.store(true, Ordering::SeqCst);
    let write = async {
        if launch {
            let (reply, _rx) = oneshot::channel();
            assert!(controlled_launch(&mut view, true, reply).await.is_none());
        } else {
            prepare_acquire(&mut view);
            assert!(view.dispatch().await.is_none());
        }
    };
    let resume = async {
        writer.waiting.notified().await;
        writer.resume.notify_one();
    };
    timeout(Duration::from_secs(5), async {
        tokio::join!(biased;write,resume)
    })
    .await
    .expect("stalled writer");
    assert!(
        writer.control.try_lock().is_ok(),
        "control lock held after poll"
    );
    assert!(
        !writer.advanced.load(Ordering::SeqCst),
        "pause advanced after the final check"
    );
    assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    assert!(
        crate::launch::try_pause_shortcuts_for_test(),
        "pause stayed blocked after the poll"
    );
}

#[tokio::test]
async fn pause_at_first_acquire_write() {
    between_check_and_write(false, false).await;
}

#[tokio::test]
async fn pause_at_final_acquire_write() {
    between_check_and_write(true, false).await;
}

#[tokio::test]
async fn pause_at_first_launch_write() {
    between_check_and_write(false, true).await;
}

#[tokio::test]
async fn pause_at_final_launch_write() {
    between_check_and_write(true, true).await;
}

#[tokio::test]
async fn unknown_write_progress_ends_the_view_without_claiming_launch_failure() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    writer.fault.store(true, Ordering::SeqCst);
    let (tx, rx) = oneshot::channel();
    assert!(controlled_launch(&mut view, true, tx).await.is_some());
    view.end_launches();
    assert_eq!(
        rx.await.unwrap().unwrap_err().code,
        ErrorCode::OutcomeUnknown
    );
    let (mut view, writer) = paired(false);
    writer.fault.store(true, Ordering::SeqCst);
    prepare_acquire(&mut view);
    assert!(view.dispatch().await.is_some());
}

#[tokio::test(start_paused = true)]
async fn deadline_without_delivery_keeps_the_connection_usable() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    writer.expire.store(true, Ordering::SeqCst);
    let (tx, rx) = oneshot::channel();
    assert!(controlled_launch(&mut view, true, tx).await.is_none());
    assert_eq!(
        rx.await.unwrap().unwrap_err().code,
        ErrorCode::TerminalUnavailable
    );
    assert!(view.lease.controls(1));
    assert!(view.lease.request(2, false));
    let release = view.lease.owed().unwrap();
    assert!(matches!(release, Owed::Release(_)));
    view.lease.sent(release, RequestId::new(7));
    prepare_acquire(&mut view);
    assert!(view.dispatch().await.is_none());
    assert_eq!(view.lease.control().state, ControlState::Watching);
    assert!(writer.bytes.lock().unwrap().is_empty());
    writer.resume.notify_one();
    assert!(view.lease.request(4, true));
    assert!(view.dispatch().await.is_none());
    assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_pause_after_the_last_writer_check_cannot_mask_a_stopped_stream() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    writer.refuse.store(true, Ordering::SeqCst);
    let (tx, rx) = oneshot::channel();
    let (ending, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(controlled_launch(&mut view, true, tx), writer.pause())
    })
    .await
    .expect("writer stopped");
    assert!(ending.is_some());
    let failure = rx.await.unwrap().unwrap_err();
    assert_eq!(failure.code, ErrorCode::TerminalUnavailable);
    assert!(!failure.message.contains("paused"));
    assert!(writer.bytes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_pause_veto_does_not_keep_a_closed_control_stream() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    let (tx, rx) = oneshot::channel();
    let close_on_pause = async {
        writer.waiting.notified().await;
        crate::launch::pause_shortcuts_for_test();
        writer.close();
        writer.resume.notify_one();
    };
    let (ending, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(controlled_launch(&mut view, true, tx), close_on_pause)
    })
    .await
    .expect("writer resumed");
    assert!(ending.is_some(), "a pause kept the closed stream");
    assert!(writer.bytes.lock().unwrap().is_empty());
    assert!(view.launches.is_empty());
    let error = rx.await.unwrap().unwrap_err();
    assert_eq!(error.code, ErrorCode::TerminalUnavailable);
    assert_eq!(error.message, "Start cancelled because the app paused.");
}

use crate::terminal::{Held, TerminalViews};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

#[derive(Debug, Clone, Copy)]
enum Change {
    Release,
    Manual,
    Replace,
    Closer,
    Close,
    Reload,
    Lost,
    Older,
    Same,
    OtherView,
    Late,
}

fn register(
    views: &TerminalViews,
    id: u64,
    page: &str,
    view: &View,
) -> (tokio::sync::watch::Sender<bool>, UnboundedReceiver<Command>) {
    let (commands, receiver) = unbounded_channel();
    let (ending, ended) = tokio::sync::watch::channel(false);
    views.lock().insert(
        id,
        Arc::new(Held {
            page: page.to_owned(),
            control: Arc::clone(&view.control),
            commands,
            ended,
        }),
    );
    (ending, receiver)
}

// Submit through the registry, but do not wait for the blocked actor to acknowledge the command.
async fn queue(request: impl std::future::Future) {
    tokio::pin!(request);
    std::future::poll_fn(|cx| {
        assert!(request.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
}

async fn submit(views: &TerminalViews, change: Change) {
    match change {
        Change::Late => {
            queue(views.input("1", Input::Release { number: 3 })).await;
            queue(views.input("1", Input::Release { number: 1 })).await;
        }
        Change::Release => queue(views.input("1", Input::Release { number: 3 })).await,
        Change::Manual => {
            queue(views.input(
                "1",
                Input::Take {
                    number: 3,
                    shortcut: None,
                },
            ))
            .await
        }
        Change::Replace => {
            queue(views.input(
                "1",
                Input::Take {
                    number: 3,
                    shortcut: Some(crate::launch::Shortcut::test(crate::launch::foreground())),
                },
            ))
            .await
        }
        Change::Closer => views.closer("1")(),
        Change::Close => queue(views.close("1")).await,
        Change::Reload => views.page_load("1", tauri::webview::PageLoadEvent::Started),
        Change::Lost => views.lose_connection("1"),
        Change::Older => queue(views.input("1", Input::Release { number: 0 })).await,
        Change::Same => queue(views.input("1", Input::Release { number: 1 })).await,
        Change::OtherView => queue(views.input("2", Input::Release { number: 3 })).await,
    }
}

async fn blocked_change(change: Change, launch: bool, prefix: bool) {
    let (mut view, writer) = paired(prefix);
    let (other, _other_writer) = paired(false);
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut pending) = register(&views, 1, "1", &view);
    let (_other_ending, mut other_pending) = register(&views, 2, "2", &other);
    prepare_acquire(&mut view);
    if launch {
        let id = RequestId::new(10);
        view.lease.sent(Owed::Acquire, id);
        assert!(
            view.lease
                .answered(id, crate::terminal::input::tests::acquired(5))
        );
    }
    let (reply, answer) = oneshot::channel();
    let send = async {
        if launch {
            controlled_launch(&mut view, true, reply).await
        } else {
            view.dispatch().await
        }
    };
    let change_during_wait = async {
        writer.waiting.notified().await;
        submit(&views, change).await;
        if matches!(change, Change::OtherView) {
            assert!(other_pending.try_recv().is_ok());
        } else {
            assert!(pending.try_recv().is_ok());
        }
        writer.resume.notify_one();
    };
    let (ending, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(send, change_during_wait)
    })
    .await
    .expect("control change blocked the writer");
    let cancelled = !matches!(change, Change::Older | Change::Same | Change::OtherView);
    assert_eq!(
        writer.writes.load(Ordering::SeqCst),
        usize::from(!cancelled),
        "shortcut survived a control change: {change:?}"
    );
    assert_eq!(ending.is_some(), prefix && cancelled);
    if let Some(ending) = ending {
        let closed = matches!(change, Change::Close | Change::Closer | Change::Reload);
        assert_eq!(
            ending.cause,
            if closed { Cause::Closed } else { Cause::Lost },
            "wrong end after prefix: {change:?}"
        );
        assert!(!ending.detach);
        assert_eq!(ending.reason.is_none(), closed);
        let reported = Arc::new(AtomicBool::new(false));
        let mark = Arc::clone(&reported);
        crate::terminal::notify_loss(
            ending.cause,
            Some(Box::new(move || mark.store(true, Ordering::SeqCst))),
        );
        assert_eq!(reported.load(Ordering::SeqCst), !closed);
    }
    assert_eq!(writer.is_closed(), prefix && cancelled);
    if cancelled {
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        if launch {
            view.end_launches();
            let error = answer.await.unwrap().unwrap_err();
            if !prefix {
                assert_eq!(error.message, "Start cancelled because control changed.");
            }
            assert_eq!(
                error.code,
                if prefix {
                    ErrorCode::OutcomeUnknown
                } else {
                    ErrorCode::TerminalUnavailable
                }
            );
        } else if !prefix {
            assert_eq!(view.lease.control().state, ControlState::Watching);
            assert_eq!(
                view.lease.control().ended.as_deref(),
                Some("Start cancelled because control changed.")
            );
        }
    }
}

async fn blocked_changes(launch: bool, prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    for change in [
        Change::Release,
        Change::Manual,
        Change::Replace,
        Change::Closer,
        Change::Close,
        Change::Reload,
        Change::Lost,
    ] {
        blocked_change(change, launch, prefix).await;
    }
}

#[tokio::test]
async fn release_before_the_first_acquire_byte() {
    blocked_changes(false, false).await;
}

#[tokio::test]
async fn release_after_an_acquire_prefix() {
    blocked_changes(false, true).await;
}

#[tokio::test]
async fn release_before_the_first_launch_byte() {
    blocked_changes(true, false).await;
}

#[tokio::test]
async fn release_after_a_launch_prefix() {
    blocked_changes(true, true).await;
}

#[tokio::test]
async fn stale_or_unrelated_requests_leave_the_writer_alone() {
    let _serial = FOREGROUND.lock().await;
    for change in [Change::Older, Change::Same, Change::OtherView] {
        for launch in [false, true] {
            for prefix in [false, true] {
                blocked_change(change, launch, prefix).await;
            }
        }
    }
}

// A synchronous channel wake can re-enter the registry and even retire the same view.
#[tokio::test]
async fn a_command_wake_can_close_and_remove_the_same_view() {
    struct CloseOnWake(Arc<TerminalViews>);
    impl std::task::Wake for CloseOnWake {
        fn wake(self: Arc<Self>) {
            assert!(self.0.held.try_lock().is_ok(), "registry held across wake");
            let entry = self.0.entry(1).unwrap();
            assert!(entry.control.try_lock().is_ok(), "control held across wake");
            self.0.closer("1")();
            self.0.lock().remove(&1);
        }
    }
    let (view, _) = paired(false);
    let views = Arc::new(TerminalViews::with(Arc::new(|| Err("no host".into()))));
    let (_ending, mut pending) = register(&views, 1, "1", &view);
    let waker = std::task::Waker::from(Arc::new(CloseOnWake(Arc::clone(&views))));
    assert!(
        pending
            .poll_recv(&mut std::task::Context::from_waker(&waker))
            .is_pending()
    );
    submit(&views, Change::Release).await;
    assert!(matches!(pending.try_recv(), Ok(Command::Input(_, _))));
    assert!(matches!(pending.try_recv(), Ok(Command::Close)));
    assert_eq!(views.held(), 0);
}

#[tokio::test]
async fn a_late_older_request_cannot_restore_a_superseded_write() {
    let _serial = FOREGROUND.lock().await;
    for launch in [false, true] {
        for prefix in [false, true] {
            blocked_change(Change::Late, launch, prefix).await;
        }
    }
}

struct ResumeOnWake<F>(std::sync::Mutex<Option<F>>);
impl<F: FnOnce() + Send> std::task::Wake for ResumeOnWake<F> {
    fn wake(self: Arc<Self>) {
        let resume = self.0.lock().unwrap().take().unwrap();
        resume();
    }
}

#[tokio::test]
async fn a_reload_marks_every_view_before_the_first_receiver_wakes() {
    let _serial = FOREGROUND.lock().await;
    for launch in [false, true] {
        for prefix in [false, true] {
            let views = Arc::new(TerminalViews::with(Arc::new(|| Err("no host".into()))));
            let (first, _) = paired(false);
            let (mut second, writer) = paired(prefix);
            let (_first_end, mut first_commands) = register(&views, 1, "main", &first);
            let (_second_end, mut second_commands) = register(&views, 2, "main", &second);
            prepare_acquire(&mut second);
            let mut send = Box::pin(async move {
                let (reply, mut answer) = oneshot::channel();
                let end = if launch {
                    controlled_launch(&mut second, true, reply).await
                } else {
                    second.dispatch().await
                };
                second.end_launches();
                if launch {
                    let failure = answer.try_recv().unwrap().unwrap_err();
                    assert_eq!(
                        failure.code,
                        if prefix {
                            ErrorCode::OutcomeUnknown
                        } else {
                            ErrorCode::TerminalUnavailable
                        }
                    );
                }
                end
            });
            assert!(
                send.as_mut()
                    .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                    .is_pending()
            );
            let (done, mut finished) = oneshot::channel();
            let reentered = Arc::clone(&views);
            let resume = move || {
                let mut take = Box::pin(reentered.input(
                    "2",
                    Input::Take {
                        number: 2,
                        shortcut: None,
                    },
                ));
                assert!(
                    matches!(
                        take.as_mut()
                            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop())),
                        std::task::Poll::Ready(Err(_))
                    ),
                    "manual takeover overtook reload"
                );
                writer.resume.notify_one();
                let result = send
                    .as_mut()
                    .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
                let std::task::Poll::Ready(ending) = result else {
                    panic!("writer did not resume")
                };
                assert_eq!(
                    writer.bytes.lock().unwrap().len(),
                    usize::from(prefix),
                    "another view sent bytes during reload"
                );
                assert_eq!(ending.map(|end| end.cause), prefix.then_some(Cause::Closed));
                done.send(()).unwrap();
            };
            let waker =
                std::task::Waker::from(Arc::new(ResumeOnWake(std::sync::Mutex::new(Some(resume)))));
            assert!(
                first_commands
                    .poll_recv(&mut std::task::Context::from_waker(&waker))
                    .is_pending()
            );
            views.page_load("main", tauri::webview::PageLoadEvent::Started);
            finished
                .try_recv()
                .expect("the first wake resumed the second writer");
            assert!(matches!(first_commands.try_recv(), Ok(Command::Close)));
            assert!(matches!(second_commands.try_recv(), Ok(Command::Close)));
        }
    }
}

#[tokio::test]
async fn the_actor_processes_the_replacement_after_an_unsent_shortcut() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    prepare_acquire(&mut view);
    let replace = async {
        writer.waiting.notified().await;
        let request = views.input(
            "1",
            Input::Take {
                number: 3,
                shortcut: None,
            },
        );
        tokio::pin!(request);
        std::future::poll_fn(|cx| {
            assert!(request.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        // The cancellation wakes the stalled write. Only the replacement receives room.
        request.await.expect("the actor took the replacement");
        writer.waiting.notified().await;
        assert!(writer.bytes.lock().unwrap().is_empty());
        writer.resume.notify_one();
        views.lose_connection("1");
    };
    let (ended, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.serve(&mut commands), replace)
    })
    .await
    .expect("the replacement takeover stalled");
    assert_eq!(ended.cause, Cause::Lost);
    assert_eq!(view.lease.control().number, 3);
    assert!(view.lease.shortcut().is_none());
    assert!(view.lease.expected_epoch().is_none());
    assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    assert!(view.lease.owns(RequestId::new(view.next_request)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn independent_writers_cannot_see_a_partly_closed_page() {
    let _serial = FOREGROUND.lock().await;
    for launch in [false, true] {
        for prefix in [false, true] {
            let views = Arc::new(TerminalViews::with(Arc::new(|| Err("no host".into()))));
            let mut running = Vec::new();
            let mut clients = Vec::new();
            for id in [1, 2] {
                let (mut view, writer) = paired(prefix);
                clients.push(register(&views, id, "main", &view));
                prepare_acquire(&mut view);
                let task = tokio::spawn(async move {
                    let (reply, mut response) = oneshot::channel();
                    let end = if launch {
                        controlled_launch(&mut view, true, reply).await
                    } else {
                        view.dispatch().await
                    };
                    view.end_launches();
                    if launch {
                        let error = response.try_recv().unwrap().unwrap_err();
                        assert_eq!(
                            error.code,
                            if prefix {
                                ErrorCode::OutcomeUnknown
                            } else {
                                ErrorCode::TerminalUnavailable
                            }
                        );
                    }
                    assert_eq!(end.map(|e| e.cause), prefix.then_some(Cause::Closed));
                });
                timeout(Duration::from_secs(5), writer.waiting.notified())
                    .await
                    .expect("blocked writer");
                running.push((writer, task));
            }
            let (paused, at_first) = std::sync::mpsc::channel();
            let (resume, go) = std::sync::mpsc::channel();
            views.entry(1).unwrap().requested().at_mark = Some((paused, go));
            let closing = Arc::clone(&views);
            let reload = std::thread::spawn(move || {
                closing.page_load("main", tauri::webview::PageLoadEvent::Started)
            });
            at_first
                .recv_timeout(Duration::from_secs(5))
                .expect("first mark");
            let both_locked = running
                .iter()
                .all(|(writer, _)| writer.control.try_lock().is_err());
            // The transport can wake either task without waiting for a close command.
            for (writer, _) in &running {
                writer.resume.notify_one();
            }
            resume.send(()).unwrap();
            reload.join().unwrap();
            assert!(both_locked, "reload exposed a partial mark");
            for (writer, task) in running {
                timeout(Duration::from_secs(5), task)
                    .await
                    .expect("writer remained blocked")
                    .unwrap();
                assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
            }
            for (_, mut commands) in clients {
                assert!(matches!(commands.try_recv(), Ok(Command::Close)));
            }
        }
    }
}

#[tokio::test]
async fn an_intentional_close_suppresses_control_updates_and_detaches_only_a_healthy_link() {
    let _serial = FOREGROUND.lock().await;
    for change in [Change::Close, Change::Closer, Change::Reload] {
        for prefix in [false, true] {
            let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
            let (mut view, writer) = paired(prefix);
            let (ending, mut commands) = register(&views, 1, "1", &view);
            let (publish, mut published) = unbounded_channel();
            view.publish = Arc::new(move |state| publish.send(state).unwrap());
            prepare_acquire(&mut view);
            let close = async {
                writer.waiting.notified().await;
                submit(&views, change).await;
                // All ordinary admissions fail now. Another close still joins this one.
                let rejected = views
                    .input(
                        "1",
                        Input::Take {
                            number: 3,
                            shortcut: None,
                        },
                    )
                    .await;
                assert!(rejected.is_err());
                let repeated = views.close("1");
                tokio::pin!(repeated);
                std::future::poll_fn(|cx| {
                    assert!(repeated.as_mut().poll(cx).is_pending());
                    std::task::Poll::Ready(())
                })
                .await;
                writer.resume.notify_one();
                repeated.await;
            };
            let serve = async {
                let end = view.serve(&mut commands).await;
                let cause = view.finish(end).await;
                crate::terminal::notify_loss(
                    cause,
                    Some(Box::new(|| panic!("close started recovery"))),
                );
                assert_eq!(cause, Cause::Closed);
                ending.send(true).unwrap();
            };
            timeout(Duration::from_secs(5), async { tokio::join!(serve, close) })
                .await
                .expect("close did not finish");
            assert!(
                published.try_recv().is_err(),
                "close published another control state"
            );
            assert_eq!(writer.detaches.load(Ordering::SeqCst), usize::from(!prefix));
            assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
            if prefix {
                assert!(matches!(commands.try_recv(), Ok(Command::Close)));
            }
            assert!(
                commands.try_recv().is_err(),
                "a repeated close notified twice"
            );
        }
    }
}

#[tokio::test]
async fn release_behind_unanswered_typing_stops_the_pending_launch() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    prepare_acquire(&mut view);
    let id = RequestId::new(10);
    view.lease.sent(Owed::Acquire, id);
    assert!(
        view.lease
            .answered(id, crate::terminal::input::tests::acquired(5))
    );
    let (tx, _rx) = oneshot::channel();
    let typing_then_release = async {
        for text in ["a", "b"] {
            let input = serde_json::from_value(serde_json::json!({
                "kind": "text", "take": 1, "text": text
            }))
            .unwrap();
            views.input("1", input).await.unwrap();
        }
        views
            .input("1", Input::Release { number: 2 })
            .await
            .unwrap();
    };
    tokio::pin!(typing_then_release);
    let intent = async {
        writer.waiting.notified().await;
        queue(typing_then_release.as_mut()).await;
        assert_eq!(commands.len(), 1);
        views.cancel_shortcut("1", 1);
        // The page cannot submit the release to the actor until it acknowledges this text.
        writer.resume.notify_one();
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(controlled_launch(&mut view, true, tx), intent)
    })
    .await
    .unwrap();
    assert!(end.is_none());
    assert_eq!(
        writer.writes.load(Ordering::SeqCst),
        0,
        "launch overtook release intent"
    );
    assert!(writer.bytes.lock().unwrap().is_empty());
    // This fixture has no grid. Continue at the ordered input writer after key encoding.
    for expected in *b"ab" {
        let Command::Input(Input::Text { take, text }, ack) = commands.try_recv().unwrap() else {
            panic!("text must precede release");
        };
        let bytes = text.into_bytes();
        assert_eq!(bytes, [expected]);
        assert!(view.write_input(take, bytes, ack).await.is_none());
        queue(typing_then_release.as_mut()).await;
    }
    let Command::Input(release @ Input::Release { number: 2 }, ack) = commands.try_recv().unwrap()
    else {
        panic!("the release must still follow the text");
    };
    assert!(view.input(release, ack).await.is_none());
    typing_then_release.await;
    assert!(view.dispatch().await.is_none());
    let ordered = writer.ordered.lock().unwrap();
    let [
        ControlFrame::Request(first),
        ControlFrame::Request(second),
        ControlFrame::Mutation(last),
    ] = ordered.as_slice()
    else {
        panic!("the program did not receive two characters followed by release");
    };
    for (call, number, byte) in [(first, 0, b'a'), (second, 1, b'b')] {
        let input: InputWriteParams = call.params.to_typed().unwrap();
        assert_eq!(input.epoch.get(), 5);
        assert_eq!(input.sequence.get(), number);
        let InputContent::Bytes { bytes } = input.input else {
            panic!("expected terminal text")
        };
        assert_eq!(bytes.as_slice(), [byte]);
    }
    let release: InputReleaseParams = last.params.to_typed().unwrap();
    assert_eq!(release.epoch.get(), 5);
}

async fn reconnect_during_shortcut(launch: bool) {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_ending, _commands) = register(&views, 1, "main", &view);
    let session = view.session_id;
    let env = view.target.environment_id;
    let links = crate::standing::tests::live_links(env, session);
    let (contact, _host) = crate::standing::tests::test_contact(&links, session);
    views.bind_contact("1", contact);
    assert!(
        links
            .attach_view(session, "screen", views.closer("1"))
            .is_ok()
    );
    prepare_acquire(&mut view);
    if launch {
        let id = RequestId::new(10);
        view.lease.sent(Owed::Acquire, id);
        assert!(
            view.lease
                .answered(id, crate::terminal::input::tests::acquired(5))
        );
    }
    let (tx, _rx) = oneshot::channel();
    let send = async {
        if launch {
            controlled_launch(&mut view, true, tx).await
        } else {
            view.dispatch().await
        }
    };
    let interrupt = async {
        writer.waiting.notified().await;
        crate::standing::tests::reconnect(&links, env, session);
        writer.resume.notify_one();
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(send, interrupt)
    })
    .await
    .unwrap();
    assert!(end.is_none());
    assert!(!writer.is_closed());
    assert_eq!(
        writer.writes.load(Ordering::SeqCst),
        0,
        "shortcut survived session reconnect"
    );
    assert!(writer.bytes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn session_reconnect_stops_the_pending_launch_on_a_live_terminal() {
    reconnect_during_shortcut(true).await;
}

#[tokio::test]
async fn session_reconnect_stops_the_pending_acquire_on_a_live_terminal() {
    reconnect_during_shortcut(false).await;
}

#[tokio::test]
async fn releasing_control_wakes_a_stalled_launch_without_waiting_for_room() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    for prefix in [false, true] {
        let (mut view, writer) = paired(prefix);
        let (_ending, _commands) = register(&views, 1, "main", &view);
        let (tx, rx) = oneshot::channel();
        let release = async {
            writer.waiting.notified().await;
            submit(&views, Change::Release).await;
        };
        let (end, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(controlled_launch(&mut view, true, tx), release)
        })
        .await
        .expect("release did not wake the writer");
        assert_eq!(end.is_some(), prefix);
        assert_eq!(writer.is_closed(), prefix);
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
        view.end_launches();
        let error = rx.await.unwrap().unwrap_err();
        assert_eq!(
            error.code,
            if prefix {
                ErrorCode::OutcomeUnknown
            } else {
                ErrorCode::TerminalUnavailable
            }
        );
    }
}

#[tokio::test]
async fn a_delayed_press_cannot_cross_a_reconnect_or_change_its_original_take() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_ending, _commands) = register(&views, 1, "main", &view);
    let env = view.target.environment_id;
    let session = view.session_id;
    let links = crate::standing::tests::live_links(env, session);
    let (contact, _host) = crate::standing::tests::test_contact(&links, session);
    views.bind_contact("1", contact);
    let original = guard_for(&view);
    crate::standing::tests::reconnect(&links, env, session);
    let mut fresh = guard_for(&view);
    fresh.number = 2;
    assert_ne!(original.contact, fresh.contact);
    assert!(view.lease.request(1, true));
    view.lease.sent(Owed::Acquire, RequestId::new(8));
    assert!(view.lease.answered(
        RequestId::new(8),
        crate::terminal::input::tests::acquired(5)
    ));
    for (guard, take) in [(original, 1), (fresh, 2)] {
        let (tx, rx) = oneshot::channel();
        let mut delayed = press(true);
        delayed.shortcut = Some((guard, take));
        assert!(view.launch(delayed, tx).await.is_none());
        assert_eq!(
            rx.await.unwrap().unwrap_err().code,
            ErrorCode::TerminalUnavailable
        );
        assert!(writer.bytes.lock().unwrap().is_empty());
        assert!(view.lease.controls(1));
    }
    views.cancel_shortcut("1", 1);
    let mut action = press(true);
    action.shortcut = Some((fresh, 1));
    let (tx, _rx) = oneshot::channel();
    let stale = async {
        writer.waiting.notified().await;
        views.cancel_shortcut("1", 1);
        views.cancel_shortcut("2", 2);
        writer.resume.notify_one();
    };
    let (ending, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.launch(action, tx), stale)
    })
    .await
    .unwrap();
    assert!(ending.is_none());
    assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    views.cancel_shortcut("1", 2);
    assert_eq!(
        view.launches.len(),
        1,
        "a full frame still needs its answer"
    );
    assert!(view.lease.controls(1));
}

#[tokio::test]
async fn shortcut_cancellation_can_precede_the_take_or_its_grant() {
    let _serial = FOREGROUND.lock().await;
    for phase in 0..3 {
        let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
        let (mut view, writer) = paired(false);
        let (_ending, _commands) = register(&views, 1, "main", &view);
        let id = RequestId::new(9);
        if phase == 0 {
            views.cancel_shortcut("1", 1);
            assert!(view.lease.request_if_free(1, guard_for(&view)));
            assert!(view.dispatch().await.is_none());
        } else {
            let env = view.target.environment_id;
            let session = view.session_id;
            let links = crate::standing::tests::live_links(env, session);
            let (contact, _host) = crate::standing::tests::test_contact(&links, session);
            views.bind_contact("1", contact);
            let answer = if phase == 1 {
                assert!(view.lease.request_if_free(1, guard_for(&view)));
                view.lease.sent(Owed::ReadLease, id);
                crate::terminal::input::tests::snapshot(4, false)
            } else {
                prepare_acquire(&mut view);
                view.lease.sent(Owed::Acquire, id);
                crate::terminal::input::tests::acquired(5)
            };
            crate::standing::tests::reconnect(&links, env, session);
            assert!(
                view.response(Response {
                    request_id: id,
                    outcome: Outcome::Ok(answer.unwrap())
                })
                .await
                .is_none()
            );
        }
        assert_eq!(view.lease.control().state, ControlState::Watching);
        assert!(writer.bytes.lock().unwrap().is_empty());
        if phase == 2 {
            assert!(matches!(view.lease.owed(), Some(Owed::Release(_))));
        }
        assert_eq!(view.lease.owed(), None);
        assert!(view.lease.request(2, true));
        assert_eq!(view.lease.owed(), Some(Owed::Acquire));
    }
}

#[tokio::test]
async fn a_late_grant_or_refusal_cannot_settle_a_different_shortcut() {
    let _serial = FOREGROUND.lock().await;
    let id = RequestId::new(9);
    for granted in [true, false] {
        let (mut view, _writer) = paired(false);
        prepare_acquire(&mut view);
        view.lease.sent(Owed::Acquire, id);
        let mut fresh = guard_for(&view);
        fresh.number = 2;
        assert!(view.lease.request_if_free(2, fresh));
        let reply = if granted {
            crate::terminal::input::tests::acquired(5)
        } else {
            crate::terminal::input::tests::refusal(ErrorCode::LeaseLost)
        };
        assert!(!view.lease.answered(id, reply));
        if granted {
            assert!(matches!(view.lease.owed(), Some(Owed::Release(_))));
        }
        assert_eq!(view.lease.owed(), Some(Owed::ReadLease));
        assert_eq!(view.lease.control().state, ControlState::Taking);
    }
}

#[tokio::test]
async fn a_cancelled_take_still_publishes_its_control_number() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let (tx, mut states) = unbounded_channel();
    view.publish = Arc::new(move |state| tx.send(state).unwrap());
    let mut shortcut = guard_for(&view);
    shortcut.number = 7;
    views.cancel_shortcut("1", 7);
    views.cancel_shortcut("1", 3);
    let request = views.input(
        "1",
        Input::Take {
            number: 4,
            shortcut: Some(shortcut),
        },
    );
    tokio::pin!(request);
    queue(request.as_mut()).await;
    let Command::Input(input, ack) = commands.try_recv().unwrap() else {
        panic!("take was dropped")
    };
    assert!(view.input(input, ack).await.is_none());
    request.await.unwrap();
    assert!(view.dispatch().await.is_none());
    let mut last = None;
    while let Ok(state) = states.try_recv() {
        last = Some(state);
    }
    let Some(TerminalViewState::Waiting { control, .. }) = last else {
        panic!("missing final state")
    };
    assert_eq!(control.number, 4);
    assert_eq!(control.state, ControlState::Watching);
    assert!(control.ended.is_some());
    assert!(writer.bytes.lock().unwrap().is_empty());
    assert_eq!(view.lease.owed(), None);
}

#[tokio::test]
async fn a_mark_during_a_partial_write_keeps_the_launch_outcome_unknown() {
    let _serial = FOREGROUND.lock().await;
    for launch in [false, true] {
        let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
        let (mut view, writer) = paired(true);
        let (_ending, _commands) = register(&views, 1, "main", &view);
        prepare_acquire(&mut view);
        let (tx, rx) = oneshot::channel();
        let send = async {
            if launch {
                controlled_launch(&mut view, true, tx).await
            } else {
                view.dispatch().await
            }
        };
        let cancel = async {
            writer.waiting.notified().await;
            views.cancel_shortcut("1", 1);
        };
        let (end, ()) = timeout(Duration::from_secs(5), async { tokio::join!(send, cancel) })
            .await
            .unwrap();
        assert_eq!(end.map(|e| e.cause), Some(Cause::Lost));
        assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
        assert_eq!(writer.bytes.lock().unwrap().len(), 1);
        assert!(writer.is_closed());
        if launch {
            view.end_launches();
            assert_eq!(
                rx.await.unwrap().unwrap_err().code,
                ErrorCode::OutcomeUnknown
            );
        }
    }
}

#[tokio::test]
async fn a_manual_take_and_direct_launch_ignore_the_highest_shortcut_mark() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_end, _commands) = register(&views, 1, "main", &view);
    views.cancel_shortcut("1", 9_007_199_254_740_991);
    assert!(view.lease.request(1, true));
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    let id = RequestId::new(view.next_request);
    assert!(
        view.lease
            .answered(id, crate::terminal::input::tests::acquired(5))
    );
    let (tx, _rx) = oneshot::channel();
    assert!(view.launch(press(false), tx).await.is_none());
    assert!(view.lease.controls(1));
    assert_eq!(writer.writes.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_shortcut_number_cannot_be_reissued_after_a_pause() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_end, mut commands) = register(&views, 1, "main", &view);
    assert!(view.lease.request(1, true));
    view.lease.sent(Owed::Acquire, RequestId::new(8));
    assert!(view.lease.answered(
        RequestId::new(8),
        crate::terminal::input::tests::acquired(5)
    ));
    for index in 0..2 {
        let pending = views.launch("1", press(true));
        tokio::pin!(pending);
        queue(pending.as_mut()).await;
        if index == 0 {
            crate::launch::pause_shortcuts_for_test();
        }
        let Command::Launch(action, reply) = commands.try_recv().unwrap() else {
            panic!("launch missing")
        };
        assert!(
            timeout(Duration::from_secs(5), view.launch(action, reply))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            pending.await.unwrap_err().code,
            ErrorCode::TerminalUnavailable
        );
        assert!(view.lease.controls(1));
        assert!(view.launches.is_empty());
    }
    assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
    assert!(writer.bytes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_shortcut_launch_requires_all_four_local_fields() {
    let _serial = FOREGROUND.lock().await;
    let valid = serde_json::json!({
        "command":{"arguments":["example"]},
        "expected_prompt_generation":"5",
        "expected_buffer_revision":"2",
        "expected_foreground":0,
        "expected_take":1,
        "shortcut":1,
        "expected_contact":kr_protocol::scalars::Uuid::NIL
    });
    let decode = |value| serde_json::from_value::<Press>(value);
    assert!(decode(valid.clone()).is_ok());
    for field in [
        "expected_foreground",
        "expected_contact",
        "expected_take",
        "shortcut",
    ] {
        let mut missing = valid.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(decode(missing).is_err(), "{field}");
        let mut null = valid.clone();
        null[field] = serde_json::Value::Null;
        assert!(decode(null).is_err(), "{field}");
    }
    for n in [
        serde_json::json!(0),
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!(9_007_199_254_740_992_u64),
    ] {
        for field in ["expected_take", "shortcut"] {
            let mut invalid = valid.clone();
            invalid[field] = n.clone();
            assert!(decode(invalid).is_err(), "{field}");
        }
    }
}

async fn blocked_snapshot(prefix: bool, pause: bool) {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(prefix);
    let (_end, mut commands) = register(&views, 1, "main", &view);
    let (tx, mut states) = unbounded_channel();
    view.publish = Arc::new(move |state| tx.send(state).unwrap());
    let take = views.input(
        "1",
        Input::Take {
            number: 7,
            shortcut: Some(guard_for(&view)),
        },
    );
    tokio::pin!(take);
    queue(take.as_mut()).await;
    let Command::Input(input, ack) = commands.try_recv().unwrap() else {
        panic!("take was dropped")
    };
    assert!(view.input(input, ack).await.is_none());
    take.await.unwrap();
    let stop = async {
        writer.waiting.notified().await;
        if pause {
            crate::launch::pause_shortcuts_for_test();
        } else {
            views.cancel_shortcut("1", 1);
        }
        // The transport never announces fresh capacity for this read.
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.dispatch(), stop)
    })
    .await
    .expect("blocked snapshot did not settle");
    assert_eq!(
        end.map(|ending| ending.cause),
        prefix.then_some(Cause::Lost)
    );
    assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
    assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
    assert_eq!(writer.is_closed(), prefix);
    if !prefix {
        let mut last = None;
        while let Ok(state) = states.try_recv() {
            last = Some(state);
        }
        let Some(TerminalViewState::Waiting { control, .. }) = last else {
            panic!("missing control")
        };
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(control.number, 7);
        assert!(control.ended.is_some());
        assert_eq!(view.lease.owed(), None);
        let manual = views.input(
            "1",
            Input::Take {
                number: 8,
                shortcut: None,
            },
        );
        tokio::pin!(manual);
        queue(manual.as_mut()).await;
        let Command::Input(input, ack) = commands.try_recv().unwrap() else {
            panic!("manual take missing")
        };
        assert!(view.input(input, ack).await.is_none());
        manual.await.unwrap();
        writer.resume.notify_one();
        assert!(view.dispatch().await.is_none());
        assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
        assert!(view.lease.shortcut().is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_snapshot_settles_the_control_without_write_capacity() {
    blocked_snapshot(false, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_snapshot_prefix_ends_only_the_affected_view() {
    blocked_snapshot(true, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_native_pause_wakes_a_snapshot_without_a_page_callback() {
    blocked_snapshot(false, true).await;
}

async fn blocked_refresh(prefix: bool, before_take: bool) {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(prefix);
    let (_end, mut commands) = register(&views, 1, "main", &view);
    let guard = guard_for(&view);
    let id = RequestId::new(9);
    if !before_take {
        prepare_acquire(&mut view);
        view.lease.sent(Owed::Acquire, id);
    }
    let (reply, answer) = oneshot::channel();
    let cancel = async {
        writer.waiting.notified().await;
        if before_take {
            queue(views.input(
                "1",
                Input::Take {
                    number: 1,
                    shortcut: Some(guard),
                },
            ))
            .await;
        }
        views.cancel_shortcut("1", 1);
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.launch_surface(reply), cancel)
    })
    .await
    .expect("surface refresh blocked cancellation");
    assert_eq!(end.map(|end| end.cause), prefix.then_some(Cause::Lost));
    assert_eq!(writer.is_closed(), prefix);
    assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
    assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
    assert!(view.launch_reads.is_empty());
    if prefix {
        return;
    }
    assert_eq!(
        answer.await.unwrap().unwrap_err().code,
        ErrorCode::TerminalUnavailable
    );
    if before_take {
        let Command::Input(input, taken) = commands.try_recv().unwrap() else {
            panic!("missing take")
        };
        assert!(view.input(input, taken).await.is_none());
    }
    assert!(view.dispatch().await.is_none());
    assert_eq!(view.lease.control().number, 1);
    assert_eq!(view.lease.control().state, ControlState::Watching);
    if !before_take {
        let granted = crate::terminal::input::tests::acquired(5).unwrap();
        assert!(
            view.response(Response {
                request_id: id,
                outcome: Outcome::Ok(granted)
            })
            .await
            .is_none()
        );
        assert!(view.dispatch().await.is_none());
        let ordered = writer.ordered.lock().unwrap();
        let [ControlFrame::Mutation(release)] = ordered.as_slice() else {
            panic!("missing release")
        };
        assert_eq!(release.method.method(), Some(Method::InputRelease));
        assert_eq!(
            release
                .params
                .to_typed::<InputReleaseParams>()
                .unwrap()
                .epoch
                .get(),
            5
        );
    }
    assert_eq!(view.lease.control().state, ControlState::Watching);
}

#[tokio::test(start_paused = true)]
async fn cancelling_during_a_surface_refresh_returns_the_late_grant() {
    blocked_refresh(false, false).await;
}

#[tokio::test(start_paused = true)]
async fn cancelling_a_partial_surface_refresh_ends_the_view() {
    blocked_refresh(true, false).await;
}

#[tokio::test(start_paused = true)]
async fn an_earlier_surface_refresh_cannot_hold_a_cancelled_take_in_the_queue() {
    blocked_refresh(false, true).await;
}

#[derive(Clone, Copy)]
enum PendingLease {
    Manual,
    Conditional,
    Snapshot,
}

async fn grant_before_refresh(lease: PendingLease, prefix: bool, probe: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(prefix);
    let (reply, mut answer) = oneshot::channel();
    let mut initial = None;
    let mut first = None;
    writer.resume.notify_one();
    if probe {
        assert!(view.launch_surface(reply).await.is_none());
        first = Some(RequestId::new(view.next_request));
    } else {
        initial = Some(reply);
    }
    match lease {
        PendingLease::Manual => assert!(view.lease.request(1, true)),
        PendingLease::Conditional => prepare_acquire(&mut view),
        PendingLease::Snapshot => assert!(view.lease.request_if_free(1, guard_for(&view))),
    }
    assert!(view.dispatch().await.is_none());
    writer.waiting.notified().await;
    let id = RequestId::new(view.next_request);
    assert!(view.lease.owns(id));
    assert_eq!(
        writer.writes.swap(0, Ordering::SeqCst),
        1 + usize::from(probe)
    );
    writer.bytes.lock().unwrap().clear();

    let grant = |request_id| {
        ControlFrame::Response(Response {
            request_id,
            outcome: Outcome::Ok(crate::terminal::input::tests::acquired(5).unwrap()),
        })
    };
    let response = if matches!(lease, PendingLease::Snapshot) {
        ControlFrame::Response(Response {
            request_id: id,
            outcome: Outcome::Ok(crate::terminal::input::tests::snapshot(4, false).unwrap()),
        })
    } else {
        grant(id)
    };
    let denied = |request_id| Response {
        request_id,
        outcome: Outcome::Error(ProtocolError::new(ErrorCode::PermissionDenied, "refused")),
    };
    // On a broken schedule, deliver the answer once the writer blocks, without
    // granting any more capacity. A deferred read returns before the first byte.
    let end = {
        let read = async {
            if let Some(request_id) = first {
                view.response(denied(request_id)).await
            } else {
                view.launch_surface(initial.unwrap()).await
            }
        };
        tokio::pin!(read);
        tokio::select! {
            biased;
            end = &mut read => {
                writer.deliver.send(response).unwrap();
                end
            }
            () = writer.waiting.notified() => {
                assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
                writer.deliver.send(response).unwrap();
                timeout(Duration::from_secs(5), read).await.expect("the blocked read held the lease reply")
            }
        }
    };
    assert!(
        end.is_none() && !writer.is_closed(),
        "the lease reply disconnected the view"
    );
    assert!(writer.bytes.lock().unwrap().is_empty());
    assert!(matches!(
        answer.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    let ControlFrame::Response(response) = timeout(Duration::from_secs(5), view.wire.recv())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("the lease reply must stay in the queue")
    };
    assert_eq!(response.request_id, id);
    assert!(view.response(response).await.is_none());
    writer.resume.notify_one();
    if matches!(lease, PendingLease::Snapshot) {
        assert!(view.dispatch().await.is_none());
        let acquire = RequestId::new(view.next_request);
        assert!(view.lease.owns(acquire));
        assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
        assert!(view.launch_reads.is_empty());
        writer.deliver.send(grant(acquire)).unwrap();
        let ControlFrame::Response(response) = timeout(Duration::from_secs(5), view.wire.recv())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("missing conditional grant")
        };
        assert!(view.response(response).await.is_none());
    }
    assert!(view.lease.controls(1));
    assert!(view.dispatch().await.is_none());
    let read = RequestId::new(view.next_request);
    let expected = if probe {
        LaunchReadStage::Probed
    } else {
        LaunchReadStage::Asked
    };
    assert_eq!(view.launch_reads[&read].stage, expected);
    let mut refusal = denied(read);
    if !probe {
        refusal.outcome = Outcome::Error(ProtocolError::new(ErrorCode::EditorBusy, "busy"));
    }
    assert!(view.response(refusal).await.is_none());
    let error = timeout(Duration::from_secs(5), answer)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.code,
        if probe {
            ErrorCode::PermissionDenied
        } else {
            ErrorCode::EditorBusy
        }
    );
    assert!(view.launch_reads.is_empty());
    assert!(view.lease.controls(1));
    assert!(!writer.is_closed());
}

#[tokio::test(start_paused = true)]
async fn a_partial_refresh_cannot_disconnect_a_valid_grant() {
    grant_before_refresh(PendingLease::Conditional, true, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_manual_grant_cannot_wait_for_a_surface_refresh() {
    grant_before_refresh(PendingLease::Manual, false, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_partial_fallback_cannot_disconnect_a_valid_grant() {
    grant_before_refresh(PendingLease::Conditional, true, true).await;
}

#[tokio::test(start_paused = true)]
async fn a_manual_grant_cannot_wait_for_a_surface_probe() {
    grant_before_refresh(PendingLease::Manual, false, true).await;
}

#[tokio::test(start_paused = true)]
async fn a_snapshot_must_settle_before_a_surface_refresh() {
    grant_before_refresh(PendingLease::Snapshot, true, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_grant_can_settle_before_the_stalled_refresh_has_room() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    prepare_acquire(&mut view);
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    writer.waiting.notified().await;
    let id = RequestId::new(view.next_request);
    assert!(view.lease.owns(id));
    assert_eq!(writer.writes.swap(0, Ordering::SeqCst), 1);
    writer.bytes.lock().unwrap().clear();
    let grant = async {
        writer.waiting.notified().await;
        writer
            .deliver
            .send(ControlFrame::Response(Response {
                request_id: id,
                outcome: Outcome::Ok(crate::terminal::input::tests::acquired(5).unwrap()),
            }))
            .unwrap();
    };
    let (reply, answer) = oneshot::channel();
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.launch_surface(reply), grant)
    })
    .await
    .expect("the refresh held the grant");
    assert!(end.is_none());
    assert_eq!(
        answer.await.unwrap().unwrap_err().code,
        ErrorCode::TerminalUnavailable
    );
    let frame = timeout(Duration::from_secs(5), view.wire.recv())
        .await
        .unwrap()
        .unwrap();
    let ControlFrame::Response(response) = frame else {
        panic!("the grant must stay in the queue")
    };
    assert!(view.response(response).await.is_none());
    assert!(view.lease.controls(1));
    assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
    assert!(!writer.is_closed());
}

#[tokio::test(start_paused = true)]
async fn the_session_read_fallback_yields_to_a_cancelled_shortcut() {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    let (_ending, _commands) = register(&views, 1, "main", &view);
    prepare_acquire(&mut view);
    view.lease.sent(Owed::Acquire, RequestId::new(9));
    let cancel = async {
        writer.waiting.notified().await;
        views.cancel_shortcut("1", 1);
    };
    let params = SessionReadParams {
        session_id: view.session_id,
    };
    let (request, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.ask(Method::SessionRead, &params), cancel)
    })
    .await
    .expect("the fallback held the cancelled take");
    assert!(matches!(request, Err(None)));
    assert!(view.dispatch().await.is_none());
    assert_eq!(view.lease.control().state, ControlState::Watching);
    assert!(writer.bytes.lock().unwrap().is_empty());
    assert!(!writer.is_closed());
}
