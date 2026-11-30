//! What a frame writer on a QUIC stream knows of the frame it was writing when its write did not
//! run to the end.
//!
//! The writer is over a real stream on a loopback connection, and the peer reads nothing until a
//! case says so. A stream takes 1,250,000 bytes from such a peer, so a frame of 1,000,000 bytes goes
//! whole and the next one goes in part and then waits: no timing is involved, the write stops where
//! the stream has no more room. A frame of the exact size that is left after that takes the last of
//! the room, and the next one then finds the stream with no room at all, before any byte of it.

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

    /// Writes the frame that takes the last of the room that [`Streams::fill`] leaves: the stream
    /// then has no room at all, so a frame offered next waits before the stream takes a byte of it.
    /// A case that offers one says so in its own words when the stream took a byte of it, which is
    /// what a room that [`ROOM_AFTER_FILL`] no longer names leaves.
    async fn exhaust(&mut self) {
        self.writer
            .write_payload(&vec![1_u8; ROOM_AFTER_FILL])
            .await
            .expect("a frame the stream has room for");
    }
}

/// The payload of the largest frame that goes whole after [`Streams::fill`], which is the room the
/// stream has then, less the frame's length prefix. It follows from the stream's window, and the
/// premise of [`Streams::exhaust`] says so when the window changes.
const ROOM_AFTER_FILL: usize = 249_973;

/// How long a case waits for the peer's stop to reach the writer, which only a fault outlasts.
const WAIT_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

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

/// A write that its caller drops before the stream took a byte of the frame leaves the writer whole:
/// the stream holds nothing of the frame, and once the peer reads and the stream has room again the
/// next frame goes whole and is the next one the peer reads.
#[tokio::test]
async fn a_write_dropped_before_a_byte_of_its_frame_went_leaves_the_writer_whole() {
    let mut streams = Streams::open().await;
    streams.fill().await;
    streams.exhaust().await;

    let mut writing = Box::pin(streams.writer.write_payload(b"a frame with no room"));
    assert!(
        poll_once(writing.as_mut()).is_pending(),
        "the frame went whole to a stream with no room, so the premise of the case is not made"
    );
    drop(writing);
    assert!(
        !streams.writer.is_mid_frame(),
        "a write dropped before the stream took a byte left the writer in the middle of a frame (or \
         the stream had room for part of it, and ROOM_AFTER_FILL is out of date)"
    );

    // The peer reads what it was sent, which gives the stream its room again.
    for _ in 0..2 {
        streams.peer.read_payload().await.expect("a frame");
    }
    tokio::time::timeout(WAIT_BOUND, streams.writer.write_payload(b"the next frame"))
        .await
        .expect("[wait] the stream gave no room after the peer read")
        .expect("the stream is whole for the next frame");
    let read = streams.peer.read_payload().await.expect("a frame");
    assert_eq!(
        read.as_deref(),
        Some(&b"the next frame"[..]),
        "the peer read something of the frame that was dropped"
    );
}

/// A frame whose write fails before the stream took a byte of it, because the peer stopped reading
/// while the frame waited for room, leaves the writer whole: nothing of the frame went, which is what
/// a caller reads to tell this failure from one that cut a frame in two.
#[tokio::test]
async fn a_frame_whose_write_fails_before_a_byte_of_it_went_leaves_the_writer_whole() {
    let mut streams = Streams::open().await;
    streams.fill().await;
    streams.exhaust().await;

    let always = |attempt: &mut dyn FnMut()| {
        attempt();
        true
    };
    let mut offering = Box::pin(
        streams
            .writer
            .offer_message_while(&"a frame with no room", &always),
    );
    assert!(
        poll_once(offering.as_mut()).is_pending(),
        "the frame went whole to a stream with no room, so the premise of the case is not made"
    );
    // The peer stops reading: the stream is stopped, and the write that waits for room fails.
    drop(streams.peer);
    let failed = tokio::time::timeout(WAIT_BOUND, offering)
        .await
        .expect("[wait] the write did not fail after the peer stopped reading");
    assert!(
        matches!(failed, Err(TransportError::Stream(_))),
        "a write to a stream its peer stopped did not fail: {failed:?}"
    );
    assert!(
        !streams.writer.is_mid_frame(),
        "a write that failed before the stream took a byte left the writer in the middle of a frame (or \
         the stream had room for part of it, and ROOM_AFTER_FILL is out of date)"
    );
}
