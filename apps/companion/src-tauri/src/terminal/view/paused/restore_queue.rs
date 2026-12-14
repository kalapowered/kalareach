//! The last page of the opening snapshot competes with moves the page already sent.
use super::*;
use crate::terminal::window::Move;
use kr_protocol::ids::{EventSequence, EventType, StreamId};
use kr_protocol::projection::{PROJECTION_ROWS_EVENT, PROJECTION_SNAPSHOT_EVENT, ProjectionEvent};

#[path = "../../../../tests/scripted_worker/projection.rs"]
mod projection;

fn saved_history() -> Anchor {
    let mut previous = Projection::new();
    let mut header = projection::snapshot(1, 40, 80, 24, 2, 1);
    header.viewport.screen_top_row = U64::new(8);
    header.viewport.left_column = U64::new(4);
    header.viewport.columns = U64::new(76);
    let rows = (2..26).map(|id| projection::row(id, "history")).collect();
    assert!(matches!(
        previous.apply(ProjectionEvent::Snapshot(Box::new(header))),
        Applied::Installing
    ));
    assert!(matches!(
        previous.apply(ProjectionEvent::Rows(projection::page(1, 40, rows, false))),
        Applied::Installed
    ));
    let anchor = Anchor::of(previous.screen().unwrap()).unwrap();
    assert!(anchor.position().is_some());
    assert_eq!(anchor.column(), 4);
    anchor
}

fn event(sequence: u64, name: &str, payload: &impl serde::Serialize) -> ControlFrame {
    ControlFrame::Notification(Notification {
        stream_id: StreamId::new("session.output").unwrap(),
        sequence: EventSequence::new(sequence),
        event_type: EventType::new(name).unwrap(),
        payload: ParamsValue::from_typed(payload).unwrap(),
    })
}

async fn opening(view: &mut View, writer: &Writer) {
    let mut header = projection::snapshot(2, 60, 80, 24, 8, 0);
    header.viewport.columns = U64::new(76);
    let rows = |range: std::ops::Range<u64>| range.map(|id| projection::row(id, "now")).collect();
    // send_and_wait keeps notifications that arrive before the subscription answer.
    // Reading just two of them leaves the final page ready without a scheduler yield.
    for frame in [
        event(0, PROJECTION_SNAPSHOT_EVENT, &header),
        event(
            1,
            PROJECTION_ROWS_EVENT,
            &projection::page(2, 60, rows(8..20), true),
        ),
        event(
            2,
            PROJECTION_ROWS_EVENT,
            &projection::page(2, 60, rows(20..32), false),
        ),
        ControlFrame::Response(Response {
            request_id: RequestId::new(view.wire.first_loop_request() + 1),
            outcome: Outcome::Ok(ParamsValue::empty()),
        }),
    ] {
        writer.deliver.send(frame).unwrap();
    }
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    let params = EventsSubscribeParams {
        session_id: view.session_id,
        attachment_id: view.attachment.attachment_id,
        streams,
        from_cursor: Nullable::some(U64::new(60)),
    };
    writer.resume.notify_one();
    view.wire
        .request(Method::EventsSubscribe, &params)
        .await
        .unwrap()
        .unwrap();
    view.next_request = view.wire.first_loop_request();
    writer.waiting.notified().await;
    assert_eq!(writer.writes.swap(0, Ordering::SeqCst), 1);
    writer.ordered.lock().unwrap().clear();
    writer.bytes.lock().unwrap().clear();
    for _ in 0..2 {
        let frame = view.wire.recv().await;
        assert!(view.receive(frame).await.is_none());
    }
    assert!(view.projection.screen().is_none());
    assert!(view.window.holds_restore());
}

async fn first_report(pans: u64, live: bool) {
    let _serial = FOREGROUND.lock().await;
    let (mut view, writer) = paired(false);
    let size = Dimensions::new(76, 24);
    let anchor = saved_history();
    let position = anchor.position();
    view.window = WindowReports::new(size, Some(anchor));
    timeout(Duration::from_secs(5), opening(&mut view, &writer))
        .await
        .expect("the opening did not finish");
    let views = TerminalViews::with(Arc::new(|| Err("no host".into())));
    let (_ending, mut commands) = register(&views, 1, "main", &view);
    for number in 1..=pans {
        views.move_window(
            "1",
            Move::Pan {
                number,
                across: 2,
                down: -1,
            },
        );
    }
    if live {
        views.move_window("1", Move::Live { number: 1 + pans });
    }
    assert_eq!(
        commands.len(),
        usize::try_from(pans).unwrap() + usize::from(live)
    );
    writer.resume.notify_one();
    let page = async {
        writer.waiting.notified().await;
        views.lose_connection("1");
    };
    let (end, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(biased;view.serve(&mut commands),page)
    })
    .await
    .expect("the ready snapshot did not produce a report");
    assert_eq!(end.cause, Cause::Lost);
    assert_eq!(writer.writes.load(Ordering::SeqCst), 1);
    let sent = writer.ordered.lock().unwrap();
    let [ControlFrame::Mutation(call)] = sent.as_slice() else {
        panic!("one viewport report expected")
    };
    assert_eq!(call.method.method(), Some(Method::AttachmentViewport));
    let report = call.params.to_typed::<AttachmentViewportParams>().unwrap();
    assert_eq!(report.dimensions, size);
    assert_eq!(report.column.get(), 4);
    if live {
        assert!(
            report.position.0.is_none(),
            "the final page overtook a queued return to Live"
        );
    } else {
        assert_eq!(
            report.position.0, position,
            "the saved history still needed its restore"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_ready_final_page_cannot_overtake_live_behind_a_pan() {
    first_report(1, true).await;
}

#[tokio::test(start_paused = true)]
async fn live_alone_preserves_the_saved_column_on_a_ready_final_page() {
    first_report(0, true).await;
}

#[tokio::test(start_paused = true)]
async fn a_pan_alone_keeps_the_required_history_restore() {
    first_report(1, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_ready_final_page_restores_uncontested_history() {
    first_report(0, false).await;
}

#[tokio::test(start_paused = true)]
async fn a_final_page_cannot_overtake_live_at_the_end_of_a_pan_burst() {
    first_report(512, true).await;
}
