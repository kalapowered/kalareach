#![cfg(test)]

//! A page returns from history before it asks for control.
use super::*;
use crate::terminal::window::Move;
use kr_protocol::projection::ProjectionEvent;

fn history(view: &mut View) {
    let mut header = projection::snapshot(1, 40, 80, 24, 2, 1);
    header.viewport.screen_top_row = U64::new(8);
    let rows = (2..26).map(|id| projection::row(id, "history")).collect();
    assert!(matches!(
        view.projection
            .apply(ProjectionEvent::Snapshot(Box::new(header))),
        Applied::Installing
    ));
    assert!(matches!(
        view.projection
            .apply(ProjectionEvent::Rows(projection::page(1, 40, rows, false))),
        Applied::Installed
    ));
    let screen = view.projection.screen().unwrap();
    view.window.installed(screen);
    view.showing = true;
}

fn returned(frame: &ControlFrame) {
    let ControlFrame::Mutation(call) = frame else {
        panic!("missing return to live")
    };
    assert_eq!(call.method.method(), Some(Method::AttachmentViewport));
    let report = call.params.to_typed::<AttachmentViewportParams>().unwrap();
    assert_eq!(report.position, Nullable::null());
    assert_eq!(report.dimensions, Dimensions::new(80, 24));
}

async fn blocked(prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(prefix);
    history(&mut view);
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let (published, mut states) = unbounded_channel();
    view.publish = Arc::new(move |state| published.send(state).unwrap());
    let shortcut = guard_for(&view);
    views.move_window("1", Move::Live { number: 1 });
    let page = async {
        writer.waiting.notified().await;
        let take = views.input(
            "1",
            Input::Take {
                number: 1,
                shortcut: Some(shortcut),
            },
        );
        tokio::pin!(take);
        queue(take.as_mut()).await;
        views.cancel_shortcut("1", 1);
        if prefix {
            return;
        }
        take.await.unwrap();
        writer.waiting.notified().await;
        assert!(writer.bytes.lock().unwrap().is_empty());
        let mut settled = false;
        while let Ok(state) = states.try_recv() {
            if let TerminalViewState::Showing { control, .. } = state {
                settled = control.number == 1
                    && control.state == ControlState::Watching
                    && control.ended.is_some();
            }
        }
        assert!(settled);
        views
            .input(
                "1",
                Input::Take {
                    number: 2,
                    shortcut: None,
                },
            )
            .await
            .unwrap();
        writer.waiting.notified().await;
        writer.resume.notify_one();
        while writer.writes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        let ControlFrame::Mutation(call) =
            kr_cbor::from_canonical_slice(&writer.bytes.lock().unwrap(), &kr_cbor::Limits::DEFAULT)
                .unwrap()
        else {
            panic!("manual acquisition missing")
        };
        assert_eq!(call.method.method(), Some(Method::InputAcquire));
        writer
            .deliver
            .send(ControlFrame::Response(Response {
                request_id: call.request_id,
                outcome: Outcome::Ok(crate::terminal::input::tests::acquired(6).unwrap()),
            }))
            .unwrap();
        while writer.writes.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.serve(&mut commands), page)
    })
    .await
    .expect("blocked history return held the queued take");
    assert_eq!(end.cause, Cause::Lost);
    assert_eq!(writer.is_closed(), prefix);
    if prefix {
        assert_eq!(writer.bytes.lock().unwrap().len(), 1);
        assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
    } else {
        assert!(view.lease.controls(2));
        assert_eq!(writer.writes.load(Ordering::SeqCst), 2);
        let ordered = writer.ordered.lock().unwrap();
        assert_eq!(ordered.len(), 1);
        returned(&ordered[0]);
    }
}

#[tokio::test]
async fn an_unsent_return_yields_to_cancellation_then_manual_control() {
    blocked(false).await;
}

#[tokio::test]
async fn an_interrupted_return_prefix_ends_the_link() {
    blocked(true).await;
}

#[tokio::test]
async fn the_release_of_a_late_grant_precedes_the_return() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    history(&mut view);
    view.window.take(Move::Live { number: 1 });
    prepare_acquire(&mut view);
    let request_id = RequestId::new(9);
    view.lease.sent(Owed::Acquire, request_id);
    assert!(view.lease.cancel_shortcut("cancelled"));
    assert!(
        view.response(Response {
            request_id,
            outcome: Outcome::Ok(crate::terminal::input::tests::acquired(6).unwrap())
        })
        .await
        .is_none()
    );
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    let ordered = writer.ordered.lock().unwrap();
    assert_eq!(ordered.len(), 2);
    let ControlFrame::Mutation(first) = &ordered[0] else {
        panic!("missing release")
    };
    assert_eq!(first.method.method(), Some(Method::InputRelease));
    returned(&ordered[1]);
}

#[tokio::test]
async fn a_fresh_return_does_not_wait_for_a_manual_grant() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    history(&mut view);
    assert!(view.lease.request(1, true));
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    let request_id = RequestId::new(view.next_request);
    assert!(view.lease.owns(request_id));
    view.window.take(Move::Live { number: 1 });
    assert!(view.dispatch().await.is_none());
    assert_eq!(writer.writes.load(Ordering::SeqCst), 2);
    returned(&writer.ordered.lock().unwrap()[0]);
    assert!(
        view.response(Response {
            request_id,
            outcome: Outcome::Ok(crate::terminal::input::tests::acquired(6).unwrap())
        })
        .await
        .is_none()
    );
    assert!(view.lease.controls(1));
}

async fn manual_report(prefix: bool) -> (View, Arc<Writer>, RequestId) {
    let (mut view, writer) = paired(prefix);
    history(&mut view);
    assert!(view.lease.request(1, true));
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    let id = RequestId::new(view.next_request);
    assert!(view.lease.owns(id));
    writer.waiting.notified().await;
    assert_eq!(writer.writes.swap(0, Ordering::SeqCst), 1);
    writer.bytes.lock().unwrap().clear();
    view.window.take(Move::Live { number: 1 });
    (view, writer, id)
}

fn grant(id: RequestId) -> ControlFrame {
    ControlFrame::Response(Response {
        request_id: id,
        outcome: Outcome::Ok(crate::terminal::input::tests::acquired(6).unwrap()),
    })
}

async fn grant_during_report(prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer, id) = manual_report(prefix).await;
    let (published, mut states) = unbounded_channel();
    view.publish = Arc::new(move |state| published.send(state).unwrap());
    let peer = async {
        writer.waiting.notified().await;
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        writer.deliver.send(grant(id)).unwrap();
        let Some(TerminalViewState::Showing { control, .. }) = states.recv().await else {
            panic!("missing grant publication")
        };
        assert_eq!(control.state, ControlState::Controlling);
        assert_eq!(control.number, 1);
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        writer.resume.notify_one();
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.dispatch(), peer)
    })
    .await
    .expect("a fresh viewport blocked the manual grant");
    assert!(end.is_none());
    assert!(!writer.is_closed());
    assert!(view.lease.controls(1));
    let sent = writer.ordered.lock().unwrap();
    assert_eq!(sent.len(), 1);
    returned(&sent[0]);
    assert_eq!(
        *writer.bytes.lock().unwrap(),
        kr_cbor::to_canonical_vec(&sent[0]).unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn a_manual_grant_does_not_wait_for_the_first_viewport_byte() {
    grant_during_report(false).await;
}

#[tokio::test(start_paused = true)]
async fn a_manual_grant_preserves_the_viewport_prefix() {
    grant_during_report(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_healthy_viewport_deadline_preserves_the_pending_grant() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer, id) = manual_report(false).await;
    writer.expire.store(true, Ordering::SeqCst);
    assert!(
        view.dispatch().await.is_none(),
        "a zero-byte deadline ended a healthy view"
    );
    assert!(view.window.unsent());
    assert!(!writer.is_closed());
    let ControlFrame::Response(reply) = grant(id) else {
        unreachable!()
    };
    assert!(view.response(reply).await.is_none());
    assert!(view.lease.controls(1));
    writer.expire.store(false, Ordering::SeqCst);
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    returned(&writer.ordered.lock().unwrap()[0]);
}

async fn withdraw_restore(live: bool) {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer) = paired(false);
    history(&mut view);
    let screen = view.projection.screen().unwrap();
    let anchor = Anchor::of(screen).expect("history position");
    assert!(anchor.position().is_some());
    view.window = WindowReports::new(Dimensions::new(80, 24), Some(anchor));
    view.window.installed(screen);
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let submit = async {
        writer.waiting.notified().await;
        if live {
            views.move_window("1", Move::Live { number: 1 });
        }
        queue(views.input(
            "1",
            Input::Take {
                number: 1,
                shortcut: None,
            },
        ))
        .await;
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.dispatch(), submit)
    })
    .await
    .unwrap();
    assert!(end.is_none());
    assert!(writer.bytes.lock().unwrap().is_empty());
    if live {
        let Command::Move(ask) = commands.try_recv().unwrap() else {
            panic!("missing return")
        };
        view.window.take(ask);
        assert!(view.dispatch().await.is_none());
    }
    let Command::Input(take, ack) = commands.try_recv().unwrap() else {
        panic!("missing take")
    };
    assert!(view.input(take, ack).await.is_none());
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    let id = RequestId::new(view.next_request);
    assert!(view.lease.owns(id));
    let ControlFrame::Response(reply) = grant(id) else {
        unreachable!()
    };
    assert!(view.response(reply).await.is_none());
    assert!(view.dispatch().await.is_none());
    assert!(
        writer.ordered.lock().unwrap().is_empty(),
        "a withdrawn restore reached the worker"
    );
    assert!(!view.window.holds_restore());
    assert!(view.lease.controls(1));
}

#[tokio::test(start_paused = true)]
async fn live_and_take_drop_the_unsent_history_restore() {
    withdraw_restore(true).await;
}

#[tokio::test(start_paused = true)]
async fn take_alone_drops_the_unsent_history_restore() {
    withdraw_restore(false).await;
}

async fn release_before_grant(prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (mut view, writer, id) = manual_report(prefix).await;
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let release = async {
        writer.waiting.notified().await;
        queue(views.input("1", Input::Release { number: 2 })).await;
        writer.deliver.send(grant(id)).unwrap();
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.dispatch(), release)
    })
    .await
    .unwrap();
    assert_eq!(end.map(|e| e.cause), prefix.then_some(Cause::Lost));
    assert_eq!(writer.is_closed(), prefix);
    assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
    if prefix {
        return;
    }
    assert!(view.window.unsent());
    let Command::Input(input, ack) = commands.try_recv().unwrap() else {
        panic!("release missing");
    };
    assert!(view.input(input, ack).await.is_none());
    assert!(view.dispatch().await.is_none());
    let frame = view.wire.recv().await;
    assert!(view.receive(frame).await.is_none());
    writer.resume.notify_one();
    assert!(view.dispatch().await.is_none());
    assert_eq!(view.lease.control().state, ControlState::Watching);
    let writes = writer.ordered.lock().unwrap();
    let [ControlFrame::Mutation(release), report] = writes.as_slice() else {
        panic!("release and retry missing");
    };
    assert_eq!(release.method.method(), Some(Method::InputRelease));
    assert_eq!(
        release
            .params
            .to_typed::<InputReleaseParams>()
            .unwrap()
            .epoch
            .get(),
        6
    );
    returned(report);
}

#[tokio::test(start_paused = true)]
async fn manual_release_returns_the_late_grant_before_the_report_retry() {
    release_before_grant(false).await;
}

#[tokio::test(start_paused = true)]
async fn manual_release_after_a_viewport_prefix_ends_the_link() {
    release_before_grant(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_conditional_grant_precedes_even_a_fresh_return() {
    let _serial = FOREGROUND.lock().await;
    for prefix in [false, true] {
        let (mut view, writer) = paired(prefix);
        history(&mut view);
        prepare_acquire(&mut view);
        let id = RequestId::new(9);
        view.lease.sent(Owed::Acquire, id);
        view.window.take(Move::Live { number: 1 });
        assert!(
            timeout(Duration::from_secs(5), view.dispatch())
                .await
                .unwrap()
                .is_none()
        );
        assert!(writer.bytes.lock().unwrap().is_empty());
        let ControlFrame::Response(reply) = grant(id) else {
            unreachable!()
        };
        assert!(view.response(reply).await.is_none());
        assert!(view.lease.controls(1));
        writer.resume.notify_one();
        assert!(view.dispatch().await.is_none());
        returned(&writer.ordered.lock().unwrap()[0]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_connection_loss_stops_the_report_without_publishing_a_queued_grant() {
    let _serial = FOREGROUND.lock().await;
    for prefix in [false, true] {
        let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
        let (mut view, writer, id) = manual_report(prefix).await;
        let (_ending, mut commands) = register(&views, 1, "main", &view);
        let lost = async {
            writer.waiting.notified().await;
            views.lose_connection("1");
            writer.deliver.send(grant(id)).unwrap();
        };
        let (end, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(view.serve(&mut commands), lost)
        })
        .await
        .unwrap();
        assert_eq!(end.cause, Cause::Lost);
        assert!(!view.lease.controls(1));
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
    }
}

fn text_input() -> Input {
    serde_json::from_value(serde_json::json!({"kind":"text","take":1,"text":"a"})).unwrap()
}

async fn held_report(prefix: bool) -> (View, Arc<Writer>) {
    let (mut view, writer, id) = manual_report(prefix).await;
    let ControlFrame::Response(answer) = grant(id) else {
        unreachable!()
    };
    assert!(view.response(answer).await.is_none());
    assert!(view.lease.controls(1));
    (view, writer)
}

async fn loss_before_capacity(prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = held_report(prefix).await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let (tx, rx) = oneshot::channel();
    assert!(view.input(text_input(), tx).await.is_none());
    rx.await.unwrap().unwrap();
    let id = RequestId::new(view.next_request);
    assert!(view.lease.owns(id));
    let (tx, mut published) = unbounded_channel();
    view.publish = Arc::new(move |state| tx.send(state).unwrap());
    let peer = async {
        writer.waiting.notified().await;
        writer
            .deliver
            .send(ControlFrame::Response(Response {
                request_id: id,
                outcome: Outcome::Error(ProtocolError::new(ErrorCode::LeaseLost, "lost")),
            }))
            .unwrap();
        let Some(TerminalViewState::Showing { control, .. }) = published.recv().await else {
            panic!("missing loss")
        };
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        assert!(matches!(
            views.input("1", text_input()).await,
            Err(Refused::NotControlling(_))
        ));
        assert_eq!(writer.ordered.lock().unwrap().len(), 1);
        writer.resume.notify_one();
        while writer.writes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.serve(&mut commands), peer)
    })
    .await
    .expect("a blocked report hid the loss of input");
    assert_eq!(end.cause, Cause::Lost);
    assert!(!writer.is_closed());
    let writes = writer.ordered.lock().unwrap();
    assert_eq!(writes.len(), 2);
    returned(&writes[1]);
    assert_eq!(
        *writer.bytes.lock().unwrap(),
        kr_cbor::to_canonical_vec(&writes[1]).unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn loss_of_input_precedes_capacity_for_a_fresh_report() {
    loss_before_capacity(false).await;
}

#[tokio::test(start_paused = true)]
async fn loss_of_input_preserves_the_report_prefix() {
    loss_before_capacity(true).await;
}

async fn launch_before_capacity(prefix: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = held_report(prefix).await;
    let (tx, rx) = oneshot::channel();
    writer.resume.notify_one();
    assert!(view.launch(press(false), tx).await.is_none());
    writer.waiting.notified().await;
    assert_eq!(writer.writes.swap(0, Ordering::SeqCst), 1);
    writer.bytes.lock().unwrap().clear();
    let id = RequestId::new(view.next_request);
    assert!(view.launches.contains_key(&id));
    let peer = async {
        writer.waiting.notified().await;
        writer
            .deliver
            .send(ControlFrame::Response(Response {
                request_id: id,
                outcome: Outcome::Error(ProtocolError::new(ErrorCode::EditorBusy, "busy")),
            }))
            .unwrap();
        assert_eq!(rx.await.unwrap().unwrap_err().code, ErrorCode::EditorBusy);
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        writer.resume.notify_one();
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.dispatch(), peer)
    })
    .await
    .expect("a viewport stalled the launch answer");
    assert!(end.is_none());
    assert!(
        view.lease.controls(1),
        "an editor refusal must keep the lease"
    );
    assert!(view.launches.is_empty());
    assert!(!writer.is_closed());
    returned(&writer.ordered.lock().unwrap()[0]);
}

#[tokio::test(start_paused = true)]
async fn a_launch_answer_precedes_the_first_viewport_byte() {
    launch_before_capacity(false).await;
}

#[tokio::test(start_paused = true)]
async fn a_launch_answer_preserves_the_viewport_prefix() {
    launch_before_capacity(true).await;
}

#[tokio::test(start_paused = true)]
async fn live_alone_replaces_a_restore_after_a_healthy_deadline() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    history(&mut view);
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let screen = view.projection.screen().unwrap();
    let mut saved = serde_json::to_value(Anchor::of(screen).unwrap()).unwrap();
    saved["column"] = serde_json::json!(3);
    let anchor: Anchor = serde_json::from_value(saved).unwrap();
    assert!(anchor.position().is_some());
    view.window = WindowReports::new(Dimensions::new(80, 24), Some(anchor));
    view.window.installed(screen);
    writer.expire.store(true, Ordering::SeqCst);
    let page = async {
        views.move_window("1", Move::Live { number: 1 });
        writer.expire.store(false, Ordering::SeqCst);
        writer.resume.notify_one();
        writer.waiting.notified().await;
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(180), async {
        tokio::join!(biased;view.serve(&mut commands),page)
    })
    .await
    .unwrap();
    assert_eq!(end.cause, Cause::Lost);
    let writes = writer.ordered.lock().unwrap();
    assert_eq!(writes.len(), 1);
    let ControlFrame::Mutation(call) = &writes[0] else {
        panic!("missing return")
    };
    let params = call.params.to_typed::<AttachmentViewportParams>().unwrap();
    assert_eq!(params.column.get(), 3);
    assert!(
        params.position.0.is_none(),
        "a healthy retry sent an obsolete history restore"
    );
}

#[tokio::test(start_paused = true)]
async fn a_healthy_deadline_retries_without_a_new_event() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    history(&mut view);
    view.window.take(Move::Live { number: 1 });
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    writer.expire.store(true, Ordering::SeqCst);
    let capacity = async {
        writer.expire.store(false, Ordering::SeqCst);
        writer.resume.notify_one();
        writer.waiting.notified().await;
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(180), async {
        tokio::join!(biased;view.serve(&mut commands),capacity)
    })
    .await
    .expect("healthy retry waited for another event");
    assert_eq!(end.cause, Cause::Lost);
    let writes = writer.ordered.lock().unwrap();
    assert_eq!(writes.len(), 1);
    returned(&writes[0]);
}

#[tokio::test(start_paused = true)]
async fn a_healthy_retry_gives_both_ready_sources_a_bounded_turn() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    history(&mut view);
    view.window.take(Move::Live { number: 1 });
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let (tx, rx) = oneshot::channel();
    view.launches.insert(
        RequestId::new(7),
        PendingLaunch {
            epoch: None,
            reply: tx,
        },
    );
    writer.expire.store(true, Ordering::SeqCst);
    let capacity = async {
        views.move_window(
            "1",
            Move::Pan {
                number: 2,
                across: 1,
                down: 0,
            },
        );
        writer.expire.store(false, Ordering::SeqCst);
        writer
            .deliver
            .send(ControlFrame::Response(Response {
                request_id: RequestId::new(7),
                outcome: Outcome::Error(ProtocolError::new(ErrorCode::EditorBusy, "busy")),
            }))
            .unwrap();
        assert_eq!(rx.await.unwrap().unwrap_err().code, ErrorCode::EditorBusy);
        writer.waiting.notified().await;
        writer.resume.notify_one();
        while writer.writes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(180), async {
        tokio::join!(biased;view.serve(&mut commands),capacity)
    })
    .await
    .expect("healthy retry starved a ready frame or command");
    assert_eq!(end.cause, Cause::Lost);
    assert_eq!(view.window.taken(), 2);
    let writes = writer.ordered.lock().unwrap();
    assert_eq!(writes.len(), 1);
    returned(&writes[0]);
}

#[derive(Clone, Copy)]
enum BeforeText {
    Resize,
    Pan,
    Live,
    Refresh,
    Mixed,
}

async fn queued_loss(before: BeforeText) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = held_report(false).await;
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let (tx, rx) = oneshot::channel();
    assert!(view.input(text_input(), tx).await.is_none());
    rx.await.unwrap().unwrap();
    let id = RequestId::new(view.next_request);
    let (tx, mut published) = unbounded_channel();
    view.publish = Arc::new(move |state| tx.send(state).unwrap());
    let peer = async {
        writer.waiting.notified().await;
        match before {
            BeforeText::Resize => views.resize("1", Dimensions::new(92, 28)),
            BeforeText::Pan => views.move_window(
                "1",
                Move::Pan {
                    number: 2,
                    across: 0,
                    down: 1,
                },
            ),
            BeforeText::Live => views.move_window("1", Move::Live { number: 2 }),
            BeforeText::Refresh => queue(views.launch_surface("1")).await,
            BeforeText::Mixed => {
                queue(views.launch_surface("1")).await;
                for number in 2..=514 {
                    views.move_window(
                        "1",
                        Move::Pan {
                            number,
                            across: 0,
                            down: 1,
                        },
                    );
                    views.resize("1", Dimensions::new(92, 28));
                }
            }
        }
        let text = views.input("1", text_input());
        tokio::pin!(text);
        queue(text.as_mut()).await;
        // Let the actor see the intervening command while the first write still owns its lease.
        tokio::task::yield_now().await;
        writer
            .deliver
            .send(ControlFrame::Response(Response {
                request_id: id,
                outcome: Outcome::Error(ProtocolError::new(ErrorCode::LeaseLost, "lost")),
            }))
            .unwrap();
        let Some(TerminalViewState::Showing { control, .. }) = published.recv().await else {
            panic!("missing loss")
        };
        assert_eq!(control.state, ControlState::Watching);
        assert!(matches!(text.await, Err(Refused::NotControlling(_))));
        assert_eq!(writer.ordered.lock().unwrap().len(), 1);
        views
            .input(
                "1",
                Input::Take {
                    number: 2,
                    shortcut: None,
                },
            )
            .await
            .unwrap();
        writer.waiting.notified().await;
        assert_eq!(writer.writes.load(Ordering::SeqCst), 0);
        assert!(writer.bytes.lock().unwrap().is_empty());
        writer.resume.notify_one();
        while writer.writes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        let ControlFrame::Mutation(acquire) =
            kr_cbor::from_canonical_slice(&writer.bytes.lock().unwrap(), &kr_cbor::Limits::DEFAULT)
                .unwrap()
        else {
            panic!("new take must reach the writer first")
        };
        assert_eq!(acquire.method.method(), Some(Method::InputAcquire));
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.serve(&mut commands), peer)
    })
    .await
    .expect("queued work held stale input and the replacement take");
    assert_eq!(end.cause, Cause::Lost);
    assert_eq!(view.lease.requested(), 2);
    assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_resize_cannot_hide_stale_input() {
    queued_loss(BeforeText::Resize).await;
}
#[tokio::test(start_paused = true)]
async fn a_pan_cannot_hide_stale_input() {
    queued_loss(BeforeText::Pan).await;
}
#[tokio::test(start_paused = true)]
async fn a_live_return_cannot_hide_stale_input() {
    queued_loss(BeforeText::Live).await;
}
#[tokio::test(start_paused = true)]
async fn a_refresh_cannot_hide_stale_input() {
    queued_loss(BeforeText::Refresh).await;
}
#[tokio::test(start_paused = true)]
async fn a_burst_of_commands_cannot_hide_stale_input() {
    queued_loss(BeforeText::Mixed).await;
}

#[tokio::test]
async fn withdrawing_stale_text_preserves_other_command_order() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, _writer) = held_report(false).await;
    let mut inbox = Inbox {
        commands: None,
        deferred: VecDeque::new(),
        frame_first: false,
        retry_turns: 0,
    };
    let first = Dimensions::new(92, 28);
    let last = Dimensions::new(96, 31);
    let (a, ra) = oneshot::channel();
    let (b, rb) = oneshot::channel();
    let (read, _) = oneshot::channel();
    for command in [
        Command::Resize(first),
        Command::Input(text_input(), a),
        Command::LaunchSurface(read),
        Command::Move(Move::Live { number: 2 }),
        Command::Input(text_input(), b),
        Command::Resize(last),
    ] {
        inbox.defer(command, &view.lease);
    }
    assert_eq!(inbox.deferred.len(), 6);
    assert!(view.lease.request(2, false));
    inbox.reject_stale(&view.lease);
    for answer in [ra, rb] {
        assert!(matches!(
            answer.await.unwrap(),
            Err(Refused::NotControlling(_))
        ));
    }
    assert!(
        matches!(inbox.deferred.make_contiguous(),[Command::Resize(size),Command::LaunchSurface(_),Command::Move(Move::Live{number:2}),Command::Resize(end)] if *size==first && *end==last)
    );
}

async fn launch_loss_during_report(prefix: bool, queued: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = held_report(prefix).await;
    let (reply, answer) = oneshot::channel();
    writer.resume.notify_one();
    assert!(view.launch(press(false), reply).await.is_none());
    let launch = RequestId::new(view.next_request);
    writer.waiting.notified().await;
    assert_eq!(writer.writes.swap(0, Ordering::SeqCst), 1);
    writer.bytes.lock().unwrap().clear();
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    let (tx, mut states) = unbounded_channel();
    view.publish = Arc::new(move |state| tx.send(state).unwrap());
    let peer = async {
        writer.waiting.notified().await;
        let text = views.input("1", text_input());
        tokio::pin!(text);
        if queued {
            views.resize("1", Dimensions::new(92, 28));
            queue(text.as_mut()).await;
            tokio::task::yield_now().await;
        }
        writer
            .deliver
            .send(ControlFrame::Response(Response {
                request_id: launch,
                outcome: Outcome::Error(ProtocolError::new(
                    ErrorCode::LeaseLost,
                    "a different attachment took control",
                )),
            }))
            .unwrap();
        let error = answer.await.unwrap().unwrap_err();
        assert_eq!(error.code, ErrorCode::LeaseLost);
        assert_eq!(error.message, "a different attachment took control");
        assert!(matches!(text.await, Err(Refused::NotControlling(_))));
        let Some(TerminalViewState::Showing { control, .. }) = states.recv().await else {
            panic!("missing control state")
        };
        assert_eq!(control.state, ControlState::Watching);
        assert_eq!(control.number, 1);
        assert!(control.ended.is_some());
        assert_eq!(writer.bytes.lock().unwrap().len(), usize::from(prefix));
        assert!(writer.ordered.lock().unwrap().is_empty());
        writer.resume.notify_one();
        while writer.writes.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(view.serve(&mut commands), peer)
    })
    .await
    .expect("launch lease loss left text waiting for the report");
    assert_eq!(end.cause, Cause::Lost);
    assert!(!writer.is_closed());
    assert!(view.launches.is_empty());
    assert!(!view.lease.controls(1));
    let sent = writer.ordered.lock().unwrap();
    assert_eq!(sent.len(), 1);
    returned(&sent[0]);
    assert_eq!(
        *writer.bytes.lock().unwrap(),
        kr_cbor::to_canonical_vec(&sent[0]).unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn launch_loss_rejects_new_text_before_the_first_report_byte() {
    launch_loss_during_report(false, false).await;
}
#[tokio::test(start_paused = true)]
async fn launch_loss_rejects_new_text_after_a_report_prefix() {
    launch_loss_during_report(true, false).await;
}
#[tokio::test(start_paused = true)]
async fn launch_loss_rejects_queued_text_before_the_first_report_byte() {
    launch_loss_during_report(false, true).await;
}
#[tokio::test(start_paused = true)]
async fn launch_loss_rejects_queued_text_after_a_report_prefix() {
    launch_loss_during_report(true, true).await;
}

fn held_without_report() -> (View, Arc<Writer>) {
    let (mut view, writer) = paired(false);
    let id = RequestId::new(9);
    assert!(view.lease.request(1, true));
    view.lease.sent(Owed::Acquire, id);
    assert!(
        view.lease
            .answered(id, crate::terminal::input::tests::acquired(6))
    );
    (view, writer)
}

#[tokio::test(start_paused = true)]
async fn a_refused_launch_cannot_end_a_reacquired_epoch() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = held_without_report();
    writer.resume.notify_one();
    let (reply, answer) = oneshot::channel();
    assert!(view.launch(press(false), reply).await.is_none());
    let launch = RequestId::new(view.next_request);
    assert!(view.lease.request(2, false));
    assert!(view.lease.request(3, true));
    assert!(view.dispatch().await.is_none());
    let acquire = RequestId::new(view.next_request);
    assert!(view.lease.owns(acquire));
    assert!(
        view.response(Response {
            request_id: acquire,
            outcome: Outcome::Ok(crate::terminal::input::tests::acquired(7).unwrap())
        })
        .await
        .is_none()
    );
    assert!(view.lease.controls(3));
    assert!(
        view.response(Response {
            request_id: launch,
            outcome: Outcome::Error(ProtocolError::new(ErrorCode::LeaseLost, "old lease"))
        })
        .await
        .is_none()
    );
    assert_eq!(
        answer.await.unwrap().unwrap_err().code,
        ErrorCode::LeaseLost
    );
    assert!(view.lease.controls(3));
    assert!(view.lease.owed().is_none());
}

fn holder_reply(id: RequestId, session_id: SessionId, input: LaunchInput) -> Response {
    let mut surface = crate::terminal::view::tests::surface()
        .to_typed::<ShellLaunchSurfaceResult>()
        .unwrap();
    surface.session_id = session_id;
    surface.input = input;
    Response {
        request_id: id,
        outcome: Outcome::Ok(ParamsValue::from_typed(&surface).unwrap()),
    }
}

#[tokio::test(start_paused = true)]
async fn a_direct_holder_answer_changes_only_its_own_current_lease() {
    let _serial = FOREGROUND.lock().await;
    for (holder, here, lost) in [
        (LaunchInput::HeldHere, true, false),
        (LaunchInput::Withheld, true, false),
        (LaunchInput::HeldElsewhere, false, false),
        (LaunchInput::Free, false, false),
        (LaunchInput::HeldElsewhere, true, true),
        (LaunchInput::Free, true, true),
    ] {
        let (mut view, writer) = held_without_report();
        writer.resume.notify_one();
        let (tx, rx) = oneshot::channel();
        assert!(view.launch_surface(tx).await.is_none());
        let id = RequestId::new(view.next_request);
        let session = if here {
            view.session_id
        } else {
            SessionId::new(kr_ipc::new_uuid())
        };
        assert!(
            view.response(holder_reply(id, session, holder))
                .await
                .is_none()
        );
        let LaunchSurfaceAnswer::Served { surface } = rx.await.unwrap().unwrap() else {
            panic!("missing surface")
        };
        assert_eq!(surface.input, holder);
        assert_eq!(
            view.lease.controls(1),
            !lost,
            "only an explicit loss on this session may end control"
        );
        assert!(view.launch_reads.is_empty() && view.deferred_reads.is_empty());
        assert!(view.launches.is_empty() && !view.needs_subscription);
        assert!(view.lease.owed().is_none());
        assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_surface_retry_records_the_epoch_when_its_read_leaves() {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = held_without_report();
    writer.resume.notify_one();
    let (tx, rx) = oneshot::channel();
    assert!(view.launch_surface(tx).await.is_none());
    let initial = RequestId::new(view.next_request);
    assert!(
        view.response(Response {
            request_id: initial,
            outcome: Outcome::Error(ProtocolError::new(ErrorCode::PermissionDenied, "probe"))
        })
        .await
        .is_none()
    );
    let probe = RequestId::new(view.next_request);
    assert_eq!(view.launch_reads[&probe].stage, LaunchReadStage::Probed);
    assert!(view.lease.request(2, false));
    assert!(view.lease.request(3, true));
    assert!(view.dispatch().await.is_none());
    let acquire = RequestId::new(view.next_request);
    assert!(
        view.response(Response {
            request_id: probe,
            outcome: Outcome::Ok(crate::terminal::view::tests::session_read())
        })
        .await
        .is_none()
    );
    assert_eq!(view.deferred_reads.len(), 1);
    assert!(
        view.response(Response {
            request_id: acquire,
            outcome: Outcome::Ok(crate::terminal::input::tests::acquired(9).unwrap())
        })
        .await
        .is_none()
    );
    assert!(view.dispatch().await.is_none());
    let retry = RequestId::new(view.next_request);
    assert_eq!(view.launch_reads[&retry].stage, LaunchReadStage::AskedAgain);
    assert!(view.lease.controls(3));
    assert!(
        view.response(holder_reply(
            retry,
            view.session_id,
            LaunchInput::HeldElsewhere
        ))
        .await
        .is_none()
    );
    assert!(rx.await.unwrap().is_ok());
    assert!(
        !view.lease.controls(3),
        "a deferred direct read must use the new epoch"
    );
    assert!(view.launch_reads.is_empty() && view.deferred_reads.is_empty());
    let count = writer.writes.load(Ordering::SeqCst);
    assert!(view.dispatch().await.is_none());
    assert_eq!(writer.writes.load(Ordering::SeqCst), count);
    assert!(view.lease.owed().is_none());
}
