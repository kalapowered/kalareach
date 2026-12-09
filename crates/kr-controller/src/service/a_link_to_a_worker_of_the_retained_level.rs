//! What a link this daemon opened carries to a worker of the retained level, for the attention
//! sources.
//!
//! The worker here is a recording one that stands for a worker of the release before. It reads the
//! frames of the link as the level it states reads them, and answers a request for a page with the
//! page that level writes. A link is bound to the level its worker states, so what is tried is that
//! the level reaches the rewrites of the entries on the real link, and not only on a codec made
//! beside it.

use std::sync::Arc;

use kr_cbor::Limits;
use kr_ipc::endpoint::Listener;
use kr_ipc::framed::split;
use kr_ipc::verify::WorkerIdentity;
use kr_protocol::attention::AttentionSourcesRequest;
use kr_protocol::envelope::ControlFrame;
use kr_protocol::frame::StreamKind;
use kr_protocol::ids::{CapabilityId, ConnectionId, RequestId};
use kr_protocol::retained::{Level, RETAINED};
use kr_protocol::scalars::{CanonicalSet, Nullable, SecretBytes32, U64};

use super::a_close_a_worker_never_answers as world;

/// Every payload the worker was sent for a request for a page, as it arrived.
type Heard = Arc<std::sync::Mutex<Vec<Vec<u8>>>>;

/// The entry of the retained level for one place, which holds its golden pair.
fn entry_at(at: &str) -> &'static kr_protocol::retained::Declared {
    RETAINED[0]
        .declared
        .iter()
        .find(|entry| entry.at == at)
        .expect("the retained level has an entry for the place")
}

/// A recording worker. A payload that is not a frame of this build's level is a request as the
/// retained level has it, and is answered with the page that level writes; one that is, is a
/// request as this build has it, and is answered with the page this build writes.
fn recording(
    heard: Heard,
) -> impl FnOnce(Listener, Arc<WorkerIdentity>, String) -> tokio::task::JoinHandle<()> {
    move |listener, identity, endpoint_text| {
        let stated: CanonicalSet<CapabilityId> =
            [CapabilityId::new(kr_protocol::local::LOCAL_ACCESS).expect("a capability")]
                .into_iter()
                .collect();
        tokio::spawn(async move {
            loop {
                let Ok((connection, peer)) = listener.accept().await else {
                    return;
                };
                let identity = Arc::clone(&identity);
                let endpoint_text = endpoint_text.clone();
                let heard = Arc::clone(&heard);
                let stated = stated.clone();
                tokio::spawn(async move {
                    let (mut reader, mut writer) = split(connection, StreamKind::Control);
                    let connection_id = ConnectionId::new(kr_ipc::new_uuid());
                    while let Ok(payload) = reader.read_payload().await {
                        let page = match Level::this().decode(&payload, &Limits::DEFAULT) {
                            Err(_) => {
                                Some(entry_at("AttentionSourcePage.receipts").golden[0].retained)
                            }
                            Ok(ControlFrame::AttentionSources(_)) => {
                                Some(entry_at("AttentionSourcePage.receipts").golden[0].current)
                            }
                            Ok(frame) => {
                                if let Some(answers) = world::handshake(
                                    &frame,
                                    &identity,
                                    &endpoint_text,
                                    connection_id,
                                    &peer,
                                    &stated,
                                ) {
                                    for answer in answers {
                                        if writer.write_message(&answer).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                                None
                            }
                        };
                        if let Some(page) = page {
                            heard
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(payload);
                            let framed = kr_protocol::frame::FrameCodec::new(StreamKind::Control)
                                .encode(page)
                                .expect("a page frames");
                            if writer.write_frame(&framed).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        })
    }
}

/// A request for a page that names the receipt position the daemon has read.
fn asking_for_a_page() -> AttentionSourcesRequest {
    AttentionSourcesRequest {
        request_id: RequestId::new(31),
        questions_after: U64::new(1),
        approvals_after: U64::new(2),
        host_events_after: U64::new(3),
        receipts_after: U64::new(7),
        max_records: U64::new(64),
        wait_ms: U64::ZERO,
        fingerprint_key: SecretBytes32::from_bytes([9; 32]),
        recorded_generation: Nullable::null(),
        item_forms: false,
    }
}

/// KR-REQ-24.20: a link bound to the retained level writes a request for a page without the
/// receipt cursor, which that level's reader refuses as a member it does not know, reads the page
/// that level answers with as one that has no receipt slice, and a link bound to this build's own
/// level carries the cursor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_bound_to_the_retained_level_sends_no_receipt_cursor_and_reads_a_page_without_receipts()
 {
    let heard: Heard = Arc::default();
    let silent = world::fake_world(recording(Arc::clone(&heard))).await;
    let retained = Level::retained(&RETAINED[0]);

    let mut kept = kr_ipc::client::BoundLink::connect_at(
        &silent.worker.endpoint,
        silent.controller.build_id.clone(),
        retained,
    )
    .await
    .expect("the link to the retained level is made");
    kept.send(&ControlFrame::AttentionSources(asking_for_a_page()))
        .await
        .expect("the request is written");
    let answered = kept.recv().await.expect("the page is read");
    let ControlFrame::AttentionSourcePage(page) = answered else {
        panic!("a page: {answered:?}");
    };
    assert_eq!(
        page.receipts,
        Nullable::null(),
        "the page of the retained level is read as one that has no receipts"
    );

    let mut own = kr_ipc::client::BoundLink::connect_at(
        &silent.worker.endpoint,
        silent.controller.build_id.clone(),
        Level::this(),
    )
    .await
    .expect("the link at this build's level is made");
    own.send(&ControlFrame::AttentionSources(asking_for_a_page()))
        .await
        .expect("the request is written");
    let answered = own.recv().await.expect("the page is read");
    assert!(matches!(answered, ControlFrame::AttentionSourcePage(_)));

    let heard = heard
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(heard.len(), 2, "one request on each link");
    let words = |payload: &[u8]| String::from_utf8_lossy(payload).into_owned();
    assert!(
        !words(&heard[0]).contains("receipts_after")
            && words(&heard[0]).contains("host_events_after"),
        "the retained level's worker was sent every cursor but the receipt one"
    );
    assert!(
        words(&heard[1]).contains("receipts_after"),
        "a worker of this build's level was sent it"
    );
    // The worker's own reading of what it was sent: the request with the cursors it knows.
    let ControlFrame::AttentionSources(read) = retained
        .decode(&heard[0], &Limits::DEFAULT)
        .expect("read under the retained level")
    else {
        panic!("a request");
    };
    assert_eq!(read.host_events_after, U64::new(3));
    assert_eq!(read.questions_after, U64::new(1));
    silent.serving.abort();
}
