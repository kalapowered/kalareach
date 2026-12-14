#![cfg(test)]

//! A queued response may require a further request while the viewport owns the writer.
use super::*;
use kr_protocol::ids::{EventSequence, EventType, StreamId};

fn grant(id: RequestId) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id: id,
        outcome: Outcome::Ok(crate::terminal::input::tests::acquired(6).unwrap()),
    })
}

fn refused(id: RequestId, code: ErrorCode) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id: id,
        outcome: Outcome::Error(ProtocolError::new(code, "refused")),
    })
}

async fn manual_acquire(view: &mut View, writer: &Writer) -> RequestId {
    assert!(view.lease.request(1, true));
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    writer.waiting.notified().await;
    let id = RequestId::new(view.next_request);
    assert!(view.lease.owns(id));
    assert_eq!(writer.writes.swap(0, Ordering::SeqCst), 1);
    writer.bytes.lock().unwrap().clear();
    id
}

fn resized(frame: &ControlFrame) {
    let ControlFrame::Mutation(call) = frame else {
        panic!("missing report")
    };
    assert_eq!(call.method.method(), Some(Method::AttachmentViewport));
    let params = call.params.to_typed::<AttachmentViewportParams>().unwrap();
    assert_eq!(params.dimensions, Dimensions::new(92, 28));
}

async fn late_grant(prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(prefix);
    let (_end, mut commands) = register(&views, 1, "main", &view);
    let id = manual_acquire(&mut view, &writer).await;
    let release = views.input("1", Input::Release { number: 2 });
    tokio::pin!(release);
    queue(release.as_mut()).await;
    let Command::Input(input, ack) = commands.try_recv().unwrap() else {
        panic!("missing release")
    };
    assert!(view.input(input, ack).await.is_none());
    release.await.unwrap();
    assert_eq!(view.lease.control().state, ControlState::Watching);
    assert!(view.dispatch().await.is_none());
    view.window.measured(Dimensions::new(92, 28));
    // On the old schedule the writer accepts the report before it hears the grant.
    // Let that write complete so the order, not a timeout, distinguishes the schedules.
    let early = {
        let dispatch = view.dispatch();
        tokio::pin!(dispatch);
        tokio::select! {
            biased;
            end = &mut dispatch => {assert!(end.is_none()); false}
            () = writer.waiting.notified() => {
                assert_eq!(writer.bytes.lock().unwrap().len(),usize::from(prefix));
                writer.deliver.send(grant(id)).unwrap();
                writer.resume.notify_one();
                assert!(timeout(Duration::from_secs(5),dispatch).await.unwrap().is_none());
                true
            }
        }
    };
    if !early {
        writer.deliver.send(grant(id)).unwrap();
    }
    if view.lease.owns(id) {
        let frame = timeout(Duration::from_secs(5), view.wire.recv())
            .await
            .unwrap();
        assert!(view.receive(frame).await.is_none());
    }
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    assert!(!writer.is_closed());
    assert_eq!(view.lease.control().state, ControlState::Watching);
    let sent = writer.ordered.lock().unwrap();
    let [ControlFrame::Mutation(release), report] = sent.as_slice() else {
        panic!("one release and one resize")
    };
    assert_eq!(
        release.method.method(),
        Some(Method::InputRelease),
        "a fresh resize overtook a late release"
    );
    assert_eq!(
        release
            .params
            .to_typed::<InputReleaseParams>()
            .unwrap()
            .epoch
            .get(),
        6
    );
    resized(report);
    assert!(!early);
}

#[tokio::test(start_paused = true)]
async fn a_released_manual_take_returns_a_late_grant_before_a_fresh_resize() {
    late_grant(false).await;
}

#[tokio::test(start_paused = true)]
async fn a_late_manual_release_precedes_even_the_first_resize_byte() {
    late_grant(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_valid_manual_grant_still_allows_a_fresh_resize() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(true);
    let id = manual_acquire(&mut view, &writer).await;
    assert!(view.receive(Ok(grant(id))).await.is_none());
    assert!(view.lease.controls(1));
    writer.resume.notify_one();
    view.window.measured(Dimensions::new(92, 28));
    assert!(view.dispatch().await.is_none());
    assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    resized(&writer.ordered.lock().unwrap()[0]);
    assert!(view.lease.controls(1));
}

async fn ordered_replies(prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(prefix);
    let (surface, mut answer) = oneshot::channel();
    writer.resume.notify_one();
    assert!(view.launch_surface(surface).await.is_none());
    let read = RequestId::new(view.next_request);
    let (launch, launched) = oneshot::channel();
    assert!(view.launch(press(false), launch).await.is_none());
    let press_id = RequestId::new(view.next_request);
    writer.waiting.notified().await;
    assert_eq!(writer.writes.swap(0, Ordering::SeqCst), 2);
    let id = manual_acquire(&mut view, &writer).await;
    view.window.measured(Dimensions::new(92, 28));
    let peer = async {
        writer.waiting.notified().await;
        writer.deliver.send(grant(id)).unwrap();
        writer
            .deliver
            .send(refused(read, ErrorCode::PermissionDenied))
            .unwrap();
        writer
            .deliver
            .send(ControlFrame::Notification(Notification {
                stream_id: StreamId::new("session.output").unwrap(),
                sequence: EventSequence::new(1),
                event_type: EventType::new(RESYNC_EVENT).unwrap(),
                payload: ParamsValue::from_typed(&serde_json::json!({
                    "reason":"projection_reset",
                    "cursor":"60",
                    "oldest_retained_cursor":"0"
                }))
                .unwrap(),
            }))
            .unwrap();
        writer
            .deliver
            .send(refused(press_id, ErrorCode::EditorBusy))
            .unwrap();
        // Reaching the last reply proves the actor consumed the preceding frames in order.
        assert_eq!(
            launched.await.unwrap().unwrap_err().code,
            ErrorCode::EditorBusy
        );
        assert!(matches!(
            answer.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(writer.ordered.lock().unwrap().is_empty());
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        writer.resume.notify_one();
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.dispatch(), peer)
    })
    .await
    .expect("a stalled report held the ordered launch reply");
    assert!(end.is_none());
    assert!(view.lease.controls(1));
    assert!(!writer.is_closed());
    let probe = {
        let sent = writer.ordered.lock().unwrap();
        let [
            report,
            ControlFrame::Request(subscribe),
            ControlFrame::Request(probe),
        ] = sent.as_slice()
        else {
            panic!("missing deferred requests")
        };
        resized(report);
        assert_eq!(subscribe.method.method(), Some(Method::EventsSubscribe));
        assert_eq!(view.resubscription, Some(subscribe.request_id));
        assert_eq!(probe.method.method(), Some(Method::SessionRead));
        assert_eq!(
            view.launch_reads[&probe.request_id].stage,
            LaunchReadStage::Probed
        );
        let bytes: Vec<_> = sent
            .iter()
            .flat_map(|f| kr_cbor::to_canonical_vec(f).unwrap())
            .collect();
        assert_eq!(*writer.bytes.lock().unwrap(), bytes);
        probe.request_id
    };
    assert!(
        view.receive(Ok(refused(probe, ErrorCode::PermissionDenied)))
            .await
            .is_none()
    );
    assert_eq!(
        answer.await.unwrap().unwrap_err().code,
        ErrorCode::PermissionDenied
    );
}

#[tokio::test(start_paused = true)]
async fn a_resubscription_and_a_probe_wait_for_the_active_report() {
    ordered_replies(false).await;
}

#[tokio::test(start_paused = true)]
async fn a_resubscription_and_a_probe_do_not_split_a_report_prefix() {
    ordered_replies(true).await;
}
