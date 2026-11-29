//! What a frame writer on a QUIC stream knows of the frame it was writing when its write did not
//! run to the end.
//!
//! The writer is over a real stream on a loopback connection, and the peer reads nothing until a
//! case says so. A stream takes 1,250,000 bytes from such a peer, so a frame of 1,000,000 bytes goes
//! whole and the next one goes in part and then waits: no timing is involved, the write stops where
//! the stream has no more room.

mod support;

use std::task::Poll;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::ALPN;
use kr_transport::codec::{FrameReader, FrameWhile, FrameWriter};
use kr_transport::error::TransportError;
use support::{Side, allow_streams, direct_addr, paired_pair};

/// A frame writer on one side of a connection and a reader on the stream's other end.
struct Streams {
    writer: FrameWriter,
    peer: FrameReader,
    /// Both devices' endpoints and the stream's other halves, which stay open for as long as the
    /// case runs: a half that is dropped stops or finishes the stream.
    _held: (Side, Side, Connection, Connection, RecvStream, SendStream),
}

impl Streams {
    async fn open() -> Self {
        let (host, client) = paired_pair().await;
        let accepting = {
            let endpoint = host.endpoint.clone();
            tokio::spawn(async move {
                let connection = endpoint
                    .accept()
                    .await
                    .expect("an incoming connection")
                    .await
                    .expect("a connection");
                allow_streams(&connection);
                connection
            })
        };
        let connection = client
            .endpoint
            .connect(direct_addr(&host), ALPN)
            .await
            .expect("a connection");
        let host_connection = accepting.await.expect("the host's task");
        let (send, client_recv) = connection.open_bi().await.expect("a stream");
        let mut writer = FrameWriter::new(send, StreamKind::Control);
        // The peer takes a stream only once a byte of it has arrived.
        writer
            .write_payload(b"the first frame")
            .await
            .expect("the first frame");
        let (host_send, host_recv) = host_connection.accept_bi().await.expect("the stream");
        let mut peer = FrameReader::new(host_recv, StreamKind::Control);
        let first = peer.read_payload().await.expect("a frame");
        assert_eq!(first.as_deref(), Some(&b"the first frame"[..]));
        Self {
            writer,
            peer,
            _held: (
                host,
                client,
                connection,
                host_connection,
                client_recv,
                host_send,
            ),
        }
    }

    /// Writes a frame that the stream takes whole, and takes the room that most of the stream's
    /// credit gives: what is left holds only the start of the next frame of this size.
    async fn fill(&mut self) {
        self.writer
            .write_payload(&vec![1_u8; 1_000_000])
            .await
            .expect("a frame the stream has room for");
    }
}

/// A check that refuses every attempt.
fn refuse(_attempt: &mut dyn FnMut()) -> bool {
    false
}

/// Polls a future once with a waker that wakes nothing.
fn poll_once<F: std::future::Future>(future: std::pin::Pin<&mut F>) -> Poll<F::Output> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    std::future::Future::poll(future, &mut context)
}

/// A frame whose check refuses before the stream took a byte of it is taken back: the writer is not
/// in the middle of a frame, the next frame is written whole, and the peer reads that frame and
/// nothing of the one that was refused.
#[tokio::test]
async fn a_frame_refused_before_a_byte_of_it_went_is_taken_back_and_the_stream_stays_whole() {
    let mut streams = Streams::open().await;
    let refused = streams
        .writer
        .offer_message_while(&"a frame that is not wanted", &refuse)
        .await
        .expect("the frame was offered");
    assert_eq!(refused, FrameWhile::Withdrawn);
    assert!(
        !streams.writer.is_mid_frame(),
        "a frame that took no byte left the writer in the middle of one"
    );

    streams
        .writer
        .write_payload(b"the next frame")
        .await
        .expect("the stream is whole for the next frame");
    let read = streams.peer.read_payload().await.expect("a frame");
    assert_eq!(
        read.as_deref(),
        Some(&b"the next frame"[..]),
        "the peer read something of the frame that was taken back"
    );
}

/// A frame whose check refuses after the stream took part of it is cut: the writer is in the middle
/// of a frame, which is what the connection's owner reads to end the connection, and it writes
/// nothing more on the stream.
#[tokio::test]
async fn a_frame_refused_after_part_of_it_went_is_cut_and_the_writer_stops() {
    let mut streams = Streams::open().await;
    streams.fill().await;

    let wanted = std::sync::atomic::AtomicBool::new(true);
    let admits = |attempt: &mut dyn FnMut()| {
        if !wanted.load(std::sync::atomic::Ordering::Acquire) {
            return false;
        }
        attempt();
        true
    };
    let message = "x".repeat(1_000_000);
    let mut offering = Box::pin(streams.writer.offer_message_while(&message, &admits));
    assert!(
        poll_once(offering.as_mut()).is_pending(),
        "the frame went whole to a peer that reads nothing, so the premise of the case is not made"
    );
    wanted.store(false, std::sync::atomic::Ordering::Release);
    let cut = poll_once(offering.as_mut());
    assert!(
        matches!(cut, Poll::Ready(Ok(FrameWhile::Cut))),
        "a frame refused after part of it went was not reported as cut: {cut:?}"
    );
    drop(offering);
    assert!(streams.writer.is_mid_frame());
    // A writer that refuses answers on the first poll. One that goes on would wait for room the
    // stream does not have, so the case reads one poll and never waits on it.
    let mut later = Box::pin(streams.writer.write_payload(b"a later frame"));
    let refused = poll_once(later.as_mut());
    assert!(
        matches!(refused, Poll::Ready(Err(TransportError::Stream(_)))),
        "the writer went on writing after a frame was cut: {refused:?}"
    );
}

/// A write that its caller drops after the stream took part of the frame leaves the writer in the
/// middle of it, and one dropped before the stream took a byte does not: the writer knows what the
/// stream holds at every await, because the stream's own write says how much it took.
#[tokio::test]
async fn a_write_dropped_after_part_of_a_frame_went_leaves_the_writer_in_the_middle_of_it() {
    let mut streams = Streams::open().await;
    streams.fill().await;
    assert!(!streams.writer.is_mid_frame());

    let payload = vec![2_u8; 1_000_000];
    let mut writing = Box::pin(streams.writer.write_payload(&payload));
    assert!(
        poll_once(writing.as_mut()).is_pending(),
        "the frame went whole to a peer that reads nothing, so the premise of the case is not made"
    );
    drop(writing);
    assert!(
        streams.writer.is_mid_frame(),
        "a write dropped after the stream took part of its frame left the writer whole"
    );
    let mut later = Box::pin(streams.writer.write_payload(b"a later frame"));
    let refused = poll_once(later.as_mut());
    assert!(
        matches!(refused, Poll::Ready(Err(TransportError::Stream(_)))),
        "the writer went on writing after a frame was dropped in the middle: {refused:?}"
    );
}
