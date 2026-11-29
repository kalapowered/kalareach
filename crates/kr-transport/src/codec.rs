//! Length-delimited KR-CBOR-1 frames over a QUIC stream.
//!
//! The framing rule is in `kr-protocol`: a four-byte unsigned big-endian length followed by one
//! KR-CBOR-1 object, with the length validated against the stream kind's bound before the payload
//! is allocated. This module is the asynchronous half of that: it reads the prefix, hands it to
//! [`kr_protocol::frame::FrameCodec`], and only then reserves a buffer. A peer that declares a
//! 4 GiB frame on an input stream is refused having cost four bytes of reading.
//!
//! Each stream also begins with its bounded 1 KiB header, which travels in the same shape so the
//! reader never has a second parsing rule to get right.
//!
//! A reader can be given [`Deadlines`]. It then takes a frame in
//! pieces, as the connection delivers them: the wait for a frame to begin is bounded by the idle
//! deadline, and each piece after the first byte by the stall deadline, so a slow link is never cut
//! for the size of a frame and a peer that stops sending part way through one is.

use std::sync::Arc;

use iroh::endpoint::{RecvStream, SendStream};
use kr_protocol::frame::{
    FRAME_LENGTH_PREFIX_LEN, FrameCodec, FrameError, StreamHeader, StreamKind,
};
use kr_protocol::limits::MAX_STREAM_HEADER_LEN;
use kr_protocol::wire::WireMessage;
use serde::Serialize;

use crate::deadlines::{Deadline, DeadlineKind, Deadlines};
use crate::error::{Result, TransportError};

/// How a frame is admitted to the stream, one attempt at a time.
///
/// It is called in the same poll as each attempt to hand bytes to the stream, with the attempt as
/// its argument. It returns `false` without making the attempt when the frame is no longer
/// admitted, and otherwise makes it once and returns `true`; whatever it holds to decide, a lock
/// on the state the decision reads, it keeps until the attempt has returned. It runs inside a
/// poll, so it must not block and must not wait on the stream.
pub type Admission<'a> = &'a (dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync);

/// Writes frames of one stream kind.
#[derive(Debug)]
pub struct FrameWriter {
    stream: SendStream,
    codec: FrameCodec,
    /// The bound in force: the stream kind's ceiling, lowered to whatever the peer negotiated.
    max_payload: usize,
    /// Whether the stream holds the start of a frame that was not finished. It is set when the
    /// stream takes the first byte of a frame and cleared when it takes the last, and it is kept
    /// when a write is dropped or fails in between: the stream then holds part of a frame, so it can
    /// carry nothing more.
    mid_frame: bool,
}

/// How a frame offered under an admission came out ([`FrameWriter::offer_message_while`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameWhile {
    /// Every byte of the frame is with the stream.
    Sent,
    /// The admission refused before the stream took a byte of the frame. The stream is whole for
    /// the next frame.
    Withdrawn,
    /// The admission refused after the stream took part of the frame. The rest is never written:
    /// the stream holds the start of a frame ([`FrameWriter::is_mid_frame`]), and the caller ends
    /// the connection, so that the peer reads a frame that stops short and acts on nothing of it.
    Cut,
}

impl FrameWriter {
    /// Wraps a send stream for one stream kind.
    #[must_use]
    pub fn new(stream: SendStream, kind: StreamKind) -> Self {
        let codec = FrameCodec::new(kind);
        Self {
            stream,
            codec,
            max_payload: codec.max_payload_len(),
            mid_frame: false,
        }
    }

    /// Lowers the bound to what the peer said it could receive.
    ///
    /// The stream kind's ceiling still applies: a negotiated value above it is ignored, because
    /// the kind's bound is part of the wire contract and not negotiable upwards.
    #[must_use]
    pub fn with_max_payload(mut self, negotiated: usize) -> Self {
        self.max_payload = self.codec.max_payload_len().min(negotiated);
        self
    }

    /// Returns the bound in force.
    #[must_use]
    pub const fn max_payload(&self) -> usize {
        self.max_payload
    }

    /// Returns the stream kind.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn kind(&self) -> StreamKind {
        self.codec.kind()
    }

    /// Sets this stream's send priority.
    ///
    /// The scheduler decides the value; see [`crate::scheduler`]. Setting it on a closed stream is
    /// not an error, because a closed stream has nothing left to prioritise.
    pub fn set_priority(&self, priority: i32) {
        let _ = self.stream.set_priority(priority);
    }

    /// Returns the send priority the connection is using for this stream, or `None` once the
    /// stream is closed and has none.
    ///
    /// This reads what was installed rather than what was asked for, which is what makes the
    /// scheduler's decision observable: a stream whose priority was never applied answers the
    /// connection's default of zero.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn priority(&self) -> Option<i32> {
        self.stream.priority().ok()
    }

    /// Writes this stream's bounded header.
    ///
    /// # Errors
    ///
    /// Returns a framing error when the header exceeds 1 KiB, and a stream error when the write
    /// fails.
    pub async fn write_header(&mut self, header: &StreamHeader) -> Result<()> {
        let encoded = header.encode()?;
        let length = u32::try_from(encoded.len()).map_err(|_| FrameError::HeaderTooLarge {
            len: encoded.len(),
            limit: MAX_STREAM_HEADER_LEN,
        })?;
        self.write_framed(&length.to_be_bytes(), &encoded).await
    }

    /// Serialises and writes one message.
    ///
    /// # Errors
    ///
    /// Returns a framing error when the message exceeds this stream kind's bound, and a stream
    /// error when the write fails.
    pub async fn write_message<T: Serialize + ?Sized>(&mut self, message: &T) -> Result<()> {
        let payload = kr_cbor::to_canonical_vec_within(
            message,
            &kr_cbor::Limits::DEFAULT.with_max_message_len(self.max_payload),
        )
        .map_err(FrameError::Cbor)?;
        self.write_payload(&payload).await
    }

    /// Frames and writes one already-canonical payload.
    ///
    /// The echo path and any forwarder that moves a frame without interpreting it use this: a
    /// payload that was accepted on the way in does not need re-encoding on the way out.
    ///
    /// # Errors
    ///
    /// Returns a framing error when the payload is empty or exceeds this stream kind's bound, and
    /// a stream error when the write fails.
    pub async fn write_payload(&mut self, payload: &[u8]) -> Result<()> {
        // A zero length is how the peer's decoder is told a frame is malformed, so a frame that
        // carries nothing is refused here rather than sent and rejected on arrival. Refusing it
        // before the write keeps a caller's mistake a local error instead of a damaged stream.
        if payload.is_empty() {
            return Err(FrameError::EmptyPayload.into());
        }
        if payload.len() > self.max_payload {
            return Err(FrameError::PayloadTooLarge {
                len: payload.len(),
                limit: self.max_payload,
            }
            .into());
        }
        // The prefix and the payload are written as they are, rather than copied into a third
        // buffer. A frame the caller already holds is not duplicated to be sent.
        let length = u32::try_from(payload.len()).map_err(|_| FrameError::PayloadTooLarge {
            len: payload.len(),
            limit: self.max_payload,
        })?;
        self.write_framed(&length.to_be_bytes(), payload).await
    }

    /// Returns whether the stream holds the start of a frame that was not finished.
    ///
    /// A write that is dropped, abandoned by its admission or failed after the stream took some of
    /// its bytes leaves the stream so: what the peer has is no whole frame, and the writer refuses
    /// every later write. A write that is dropped before the stream took a byte leaves the stream
    /// whole, and the next frame is written as usual. The answer is exact at every point where a
    /// write can be dropped, because the stream's own write says how much it took, and a dropped
    /// write took nothing more.
    #[must_use]
    pub const fn is_mid_frame(&self) -> bool {
        self.mid_frame
    }

    /// Refuses a write on a stream that holds the start of a frame, and resets the stream.
    fn refuse_mid_frame(&mut self) -> Result<()> {
        if self.mid_frame {
            self.reset();
            return Err(TransportError::Stream(
                "a cancelled write left this stream incomplete".to_owned(),
            ));
        }
        Ok(())
    }

    /// Writes one frame's prefix and payload, in that order and as one unit.
    ///
    /// The write goes through `SendStream::write`, which is safe to cancel and says how many bytes
    /// it took, and so the writer knows at every await how much of the frame the stream holds
    /// ([`FrameWriter::is_mid_frame`]). A caller that drops the future part way through leaves a
    /// prefix of one frame on the stream, and the next frame written after it would be read as the
    /// rest of that one, so a writer in that state refuses and resets the stream.
    async fn write_framed(&mut self, prefix: &[u8], payload: &[u8]) -> Result<()> {
        self.refuse_mid_frame()?;
        for part in [prefix, payload] {
            let mut rest = part;
            while !rest.is_empty() {
                let taken = self
                    .stream
                    .write(rest)
                    .await
                    .map_err(|error| TransportError::Stream(error.to_string()))?;
                self.mid_frame = true;
                rest = &rest[taken..];
            }
        }
        self.mid_frame = false;
        Ok(())
    }

    /// Writes one message while `admits` holds, and says whether it went.
    ///
    /// `admits` is evaluated in the same poll as every attempt to hand bytes to the stream, and
    /// that attempt is made inside it ([`Admission`]), so no byte of this frame reaches the stream
    /// without it having held at that moment, and what it holds stays held until the attempt has
    /// ended. That is what makes an authority check a delivery barrier rather than a check before a
    /// wait: a frame queued behind a peer that has stopped reading is abandoned where it waits,
    /// however long it waits there, and a change of what the check reads waits for an attempt in
    /// progress rather than falling between the check and the write.
    ///
    /// An abandoned frame leaves the stream in pieces when part of it had already gone, so the
    /// stream is reset and carries nothing more. That is the right end for a stream whose
    /// authority went: the peer sees the stream gone rather than a frame it can complete. A frame
    /// abandoned before any byte went resets the stream all the same; a caller that keeps the
    /// stream for the next frame in that case offers the frame with
    /// [`FrameWriter::offer_message_while`].
    ///
    /// # Errors
    ///
    /// Returns a framing error when the message exceeds this stream kind's bound, and a stream
    /// error when the write fails or the peer has stopped reading.
    pub async fn write_message_while<T: Serialize + ?Sized>(
        &mut self,
        message: &T,
        admits: Admission<'_>,
    ) -> Result<bool> {
        let payload = kr_cbor::to_canonical_vec_within(
            message,
            &kr_cbor::Limits::DEFAULT.with_max_message_len(self.max_payload),
        )
        .map_err(FrameError::Cbor)?;
        self.write_payload_while(&payload, admits).await
    }

    /// Writes one already-canonical payload while `admits` holds, and says whether it went.
    ///
    /// # Errors
    ///
    /// Returns a framing error when the payload is empty or exceeds this stream kind's bound, and
    /// a stream error when the write fails or the peer has stopped reading.
    pub async fn write_payload_while(
        &mut self,
        payload: &[u8],
        admits: Admission<'_>,
    ) -> Result<bool> {
        let sent = self.offer_payload_while(payload, admits).await? == FrameWhile::Sent;
        if !sent {
            self.reset();
        }
        Ok(sent)
    }

    /// Offers one message while `admits` holds, and says how it came out, leaving what a refusal
    /// means to the caller.
    ///
    /// The admission is held as [`FrameWriter::write_message_while`] holds it. The difference is
    /// the end of a refused frame: nothing is reset here. A refusal before the stream took a byte
    /// is [`FrameWhile::Withdrawn`] and leaves the stream whole for the next frame. A refusal after
    /// it took part is [`FrameWhile::Cut`], and the caller ends the connection.
    ///
    /// # Errors
    ///
    /// As [`FrameWriter::write_message_while`].
    pub async fn offer_message_while<T: Serialize + ?Sized>(
        &mut self,
        message: &T,
        admits: Admission<'_>,
    ) -> Result<FrameWhile> {
        let payload = kr_cbor::to_canonical_vec_within(
            message,
            &kr_cbor::Limits::DEFAULT.with_max_message_len(self.max_payload),
        )
        .map_err(FrameError::Cbor)?;
        self.offer_payload_while(&payload, admits).await
    }

    async fn offer_payload_while(
        &mut self,
        payload: &[u8],
        admits: Admission<'_>,
    ) -> Result<FrameWhile> {
        if payload.is_empty() {
            return Err(FrameError::EmptyPayload.into());
        }
        if payload.len() > self.max_payload {
            return Err(FrameError::PayloadTooLarge {
                len: payload.len(),
                limit: self.max_payload,
            }
            .into());
        }
        let length = u32::try_from(payload.len()).map_err(|_| FrameError::PayloadTooLarge {
            len: payload.len(),
            limit: self.max_payload,
        })?;
        self.write_framed_while(&length.to_be_bytes(), payload, admits)
            .await
    }

    /// Writes one frame in attempts, each of which `admits` has to admit.
    async fn write_framed_while(
        &mut self,
        prefix: &[u8],
        payload: &[u8],
        admits: Admission<'_>,
    ) -> Result<FrameWhile> {
        self.refuse_mid_frame()?;
        for part in [prefix, payload] {
            let mut written = 0;
            while written < part.len() {
                let stream = &mut self.stream;
                let attempt = std::future::poll_fn(|context| {
                    // In the same poll as the attempt, and the attempt inside it. A poll that
                    // hands bytes to the stream is a poll in which this held, and went on holding
                    // until the bytes were handed over; a wake that arrives after the authority
                    // went returns here and abandons the frame instead.
                    let mut polled = None;
                    let admitted = admits(&mut || {
                        polled = Some(
                            std::pin::Pin::new(&mut *stream).poll_write(context, &part[written..]),
                        );
                    });
                    match polled {
                        Some(poll) if admitted => poll.map(Some),
                        _ => std::task::Poll::Ready(None),
                    }
                })
                .await;
                match attempt {
                    None => {
                        return Ok(if self.mid_frame {
                            FrameWhile::Cut
                        } else {
                            FrameWhile::Withdrawn
                        });
                    }
                    Some(Ok(0)) => {
                        return Err(TransportError::Stream(
                            "the peer accepted none of this frame".to_owned(),
                        ));
                    }
                    Some(Ok(accepted)) => {
                        written += accepted;
                        self.mid_frame = true;
                    }
                    Some(Err(error)) => return Err(TransportError::Stream(error.to_string())),
                }
            }
        }
        self.mid_frame = false;
        Ok(FrameWhile::Sent)
    }

    /// Finishes the stream, telling the peer no more frames follow.
    ///
    /// # Errors
    ///
    /// Returns a stream error when the stream was already closed by the peer.
    pub fn finish(&mut self) -> Result<()> {
        self.stream
            .finish()
            .map_err(|error| TransportError::Stream(error.to_string()))
    }

    /// Finishes the stream and waits for the peer to acknowledge what was written.
    ///
    /// A refusal is the last thing a connection says before it goes away, and a connection that is
    /// closed the instant after a write can discard that write. Waiting for the acknowledgement,
    /// bounded so a silent peer cannot hold the host, is what makes the refusal arrive.
    pub async fn finish_and_flush(&mut self, within: std::time::Duration) {
        if self.stream.finish().is_err() {
            return;
        }
        let _ = tokio::time::timeout(within, self.stream.stopped()).await;
    }

    /// Resets the stream, discarding anything still queued.
    ///
    /// This is how a revoked data stream ends: the peer learns the stream is gone rather than
    /// seeing a clean end of data it might mistake for completion.
    pub fn reset(&mut self) {
        let _ = self
            .stream
            .reset(iroh::endpoint::VarInt::from(STREAM_REVOKED));
    }
}

/// The error a stream that ended part way through a frame is read as.
fn ended_inside_a_frame(read: usize) -> TransportError {
    TransportError::Stream(format!(
        "the stream ended {read} bytes into a frame, with the rest still to come"
    ))
}

/// The QUIC application error code a revoked stream is reset with.
///
/// Closing or failing the control stream revokes every data stream it authorised; the peer sees
/// this code rather than an ordinary end of stream.
pub const STREAM_REVOKED: u32 = 1;

/// Reads frames of one stream kind.
#[derive(Debug)]
pub struct FrameReader {
    stream: RecvStream,
    codec: FrameCodec,
    /// The bound in force: the stream kind's ceiling, lowered to whatever this side declared.
    max_payload: usize,
    /// Set while a read is in progress. A read that never completed consumed part of a frame, so
    /// the byte after it is not a length prefix and the stream can carry nothing more.
    interrupted: bool,
    /// The deadlines a frame is read under, when it is read under any.
    deadlines: Option<Arc<dyn Deadlines>>,
    /// Whether the wait for a frame to begin is held to [`DeadlineKind::Idle`], when the reader
    /// has deadlines at all.
    idle_bound: bool,
}

/// How far a read into a buffer got.
enum Filled {
    /// The buffer is full.
    Complete,
    /// The peer ended the stream after this many bytes.
    Ended(usize),
}

impl FrameReader {
    /// Wraps a receive stream for one stream kind.
    #[must_use]
    pub fn new(stream: RecvStream, kind: StreamKind) -> Self {
        let codec = FrameCodec::new(kind);
        Self {
            stream,
            codec,
            max_payload: codec.max_payload_len(),
            interrupted: false,
            deadlines: None,
            idle_bound: true,
        }
    }

    /// Holds every frame this reader reads to `deadlines`.
    ///
    /// The wait for a frame to begin is bounded by [`DeadlineKind::Idle`], unless the reader was
    /// told to leave it open ([`FrameReader::without_idle_deadline`]), and each piece of a frame
    /// that arrives after it has begun by [`DeadlineKind::Stall`]. A read that is cut ends with
    /// [`TransportError::Deadline`], stops the stream and leaves the reader refusing every further
    /// read, since part of a frame has been consumed. A reader that was given none waits for its
    /// peer for as long as the peer takes.
    #[must_use]
    pub fn with_deadlines(mut self, deadlines: Arc<dyn Deadlines>) -> Self {
        self.deadlines = Some(deadlines);
        self
    }

    /// Leaves the wait for a frame to begin without a deadline.
    ///
    /// For a stream that is quiet for as long as its peer has nothing to say. A frame that has
    /// begun is still held to [`DeadlineKind::Stall`]: what this lifts is the bound on the quiet
    /// between frames, and nothing else.
    #[must_use]
    pub fn without_idle_deadline(mut self) -> Self {
        self.idle_bound = false;
        self
    }

    /// Lowers the bound to what this side declared it could receive.
    ///
    /// The stream kind's ceiling still applies. A peer that declares a larger frame than the
    /// negotiated limit is refused before the payload is allocated.
    #[must_use]
    pub fn with_max_payload(mut self, negotiated: usize) -> Self {
        self.max_payload = self.codec.max_payload_len().min(negotiated);
        self
    }

    /// Returns the bound in force.
    #[must_use]
    pub const fn max_payload(&self) -> usize {
        self.max_payload
    }

    /// Returns the stream kind.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn kind(&self) -> StreamKind {
        self.codec.kind()
    }

    /// Returns the same stream, read as another kind.
    ///
    /// A stream's kind is declared in its header, so the header itself has to be read before the
    /// kind is known. The reader that read it is rebound here, once, to the kind it declared.
    #[must_use]
    pub fn for_kind(self, kind: StreamKind) -> Self {
        let codec = FrameCodec::new(kind);
        Self {
            stream: self.stream,
            codec,
            max_payload: codec.max_payload_len(),
            interrupted: self.interrupted,
            deadlines: self.deadlines,
            idle_bound: self.idle_bound,
        }
    }

    /// Returns true when this stream carried QUIC 0-RTT data.
    ///
    /// Version 1 accepts no application mutation in 0-RTT, so every request that arrives here is
    /// classified before it is admitted.
    #[must_use]
    pub fn is_zero_rtt(&self) -> bool {
        self.stream.is_0rtt()
    }

    /// Reads this stream's bounded header.
    ///
    /// # Errors
    ///
    /// Returns a framing error when the declared header exceeds 1 KiB or is not canonical, and a
    /// stream error when the peer ended the stream first.
    pub async fn read_header(&mut self) -> Result<StreamHeader> {
        let declared = self.read_length(MAX_STREAM_HEADER_LEN).await?;
        let mut buffer = vec![0u8; declared];
        self.read_exact(&mut buffer).await?;
        Ok(StreamHeader::decode(&buffer)?)
    }

    /// Reads one frame and deserialises it, or returns `None` when the peer ended the stream.
    ///
    /// The payload passes every byte rule and then its schema before the typed decoder runs, so a
    /// frame with a duplicate key, invalid UTF-8 or a field its schema does not declare is refused
    /// without the typed decoder seeing it.
    ///
    /// # Errors
    ///
    /// Returns a framing error when the declared length exceeds this stream kind's bound or the
    /// payload is not a canonical message of the expected shape.
    pub async fn read_message<T: WireMessage>(&mut self) -> Result<Option<T>> {
        self.read_message_within(self.max_payload).await
    }

    /// Reads one frame's raw payload, or returns `None` when the peer ended the stream.
    ///
    /// Terminal bytes are not canonical CBOR objects in their own right; they arrive inside a
    /// message. This exists for the parts of the connection that forward a payload without
    /// interpreting it.
    ///
    /// # Errors
    ///
    /// As [`FrameReader::read_message`], without the deserialisation step.
    #[cfg(any(test, feature = "testing"))]
    pub async fn read_payload(&mut self) -> Result<Option<Vec<u8>>> {
        self.read_payload_within(self.max_payload).await
    }

    /// Reads one frame's payload under a bound tighter than the stream kind's own.
    ///
    /// The pre-authorisation pairing surface uses this: its messages are small, and an unpaired
    /// peer has no business making the host reserve a megabyte.
    ///
    /// # Errors
    ///
    /// As the test-only `FrameReader::read_payload`, with `limit` applied as well.
    pub async fn read_payload_within(&mut self, limit: usize) -> Result<Option<Vec<u8>>> {
        // `RecvStream::read_exact` is not cancellation safe: a caller that drops the future part
        // way through has consumed bytes from the middle of a frame, and the next read would treat
        // the remainder as a length prefix. The flag is set before the first await and cleared only
        // when a whole frame has been read, so an interrupted reader refuses to carry on.
        if self.interrupted {
            self.stop();
            return Err(TransportError::Stream(
                "this stream stopped part way through a frame".to_owned(),
            ));
        }
        self.interrupted = true;
        let outcome = self.read_one(limit).await;
        // The flag is cleared only by a complete frame or a clean end of stream. An error can have
        // consumed a length prefix without its body — a frame past the bound is the ordinary case —
        // and the next read would treat that body as another prefix.
        if outcome.is_ok() {
            self.interrupted = false;
        }
        outcome
    }

    async fn read_one(&mut self, limit: usize) -> Result<Option<Vec<u8>>> {
        let mut prefix = [0u8; FRAME_LENGTH_PREFIX_LEN];
        match self.fill(&mut prefix, DeadlineKind::Idle).await? {
            Filled::Complete => {}
            Filled::Ended(0) => return Ok(None),
            Filled::Ended(read) => return Err(ended_inside_a_frame(read)),
        }
        let declared = self.codec.decode_length(prefix)?;
        let limit = limit.min(self.max_payload);
        if declared > limit {
            return Err(FrameError::PayloadTooLarge {
                len: declared,
                limit,
            }
            .into());
        }
        let mut payload = vec![0u8; declared];
        match self.fill(&mut payload, DeadlineKind::Stall).await? {
            Filled::Complete => Ok(Some(payload)),
            Filled::Ended(read) => Err(ended_inside_a_frame(read)),
        }
    }

    /// Reads into `buffer` until it is full or the peer ends the stream.
    ///
    /// The first piece is waited for under `first` and every later one under the stall deadline,
    /// each started afresh, so what is bounded is the time without progress and never the time a
    /// frame takes. The read it waits on is the connection's own and loses nothing when it is
    /// dropped, but the stream is stopped when a deadline cuts it all the same: a peer that stalled
    /// is not owed another frame.
    async fn fill(&mut self, buffer: &mut [u8], first: DeadlineKind) -> Result<Filled> {
        let mut filled = 0;
        while filled < buffer.len() {
            let kind = if filled == 0 {
                first
            } else {
                DeadlineKind::Stall
            };
            let source = if kind == DeadlineKind::Idle && !self.idle_bound {
                None
            } else {
                self.deadlines.as_ref()
            };
            let mut deadline = Deadline::start(source, kind);
            let read = tokio::select! {
                read = self.stream.read(&mut buffer[filled..]) => Some(read),
                () = &mut deadline => None,
            };
            match read {
                Some(Ok(Some(count))) => filled += count,
                Some(Ok(None)) => return Ok(Filled::Ended(filled)),
                Some(Err(error)) => return Err(TransportError::of_read(&error)),
                None => {
                    self.stop();
                    return Err(TransportError::Deadline(kind));
                }
            }
        }
        Ok(Filled::Complete)
    }

    /// Reads one bounded frame and deserialises it.
    ///
    /// # Errors
    ///
    /// As [`FrameReader::read_message`], with `limit` applied as well.
    pub async fn read_message_within<T: WireMessage>(&mut self, limit: usize) -> Result<Option<T>> {
        let Some(payload) = self.read_payload_within(limit).await? else {
            return Ok(None);
        };
        let limits = kr_cbor::Limits::DEFAULT.with_max_message_len(limit);
        let message = kr_protocol::wire::decode(&payload, &limits).map_err(FrameError::Cbor)?;
        Ok(Some(message))
    }

    async fn read_length(&mut self, limit: usize) -> Result<usize> {
        let mut prefix = [0u8; FRAME_LENGTH_PREFIX_LEN];
        self.stream
            .read_exact(&mut prefix)
            .await
            .map_err(|error| TransportError::of_exact_read(&error))?;
        let declared = u32::from_be_bytes(prefix) as usize;
        if declared == 0 {
            return Err(FrameError::EmptyPayload.into());
        }
        if declared > limit {
            return Err(FrameError::HeaderTooLarge {
                len: declared,
                limit,
            }
            .into());
        }
        Ok(declared)
    }

    async fn read_exact(&mut self, buffer: &mut [u8]) -> Result<()> {
        self.stream
            .read_exact(buffer)
            .await
            .map_err(|error| TransportError::of_exact_read(&error))
    }

    /// Completes with the error a read of the stream gives when the peer has reset it, carrying the
    /// peer's own code, or when the connection is lost, and with `None` when no reset can come any
    /// more because the stream was finished and all of it received, or was stopped here. It takes
    /// no data from the stream, and is safe to cancel.
    pub async fn peer_reset(&mut self) -> Option<TransportError> {
        match self.stream.received_reset().await {
            Ok(Some(code)) => Some(TransportError::Stream(
                iroh::endpoint::ReadError::Reset(code).to_string(),
            )),
            Err(error) => Some(TransportError::of_reset_wait(&error)),
            Ok(None) => None,
        }
    }

    /// Stops the stream, telling the peer this side will read nothing more.
    pub fn stop(&mut self) {
        let _ = self
            .stream
            .stop(iroh::endpoint::VarInt::from(STREAM_REVOKED));
    }
}

#[cfg(test)]
mod tests {
    use kr_protocol::frame::{FrameCodec, StreamKind};

    /// KR-REQ-23.11: a declared length past the stream kind's bound is refused before allocation.
    #[test]
    fn a_length_beyond_the_stream_kinds_bound_is_refused_before_allocation() {
        let codec = FrameCodec::new(StreamKind::TerminalInput);
        let declared = u32::MAX.to_be_bytes();
        let error = codec.decode_length(declared).expect_err("a refusal");
        assert!(matches!(
            error,
            kr_protocol::frame::FrameError::PayloadTooLarge { .. }
        ));
    }

    /// KR-REQ-23.12: the attachment frame bound cannot be used on a control stream.
    #[test]
    fn an_attachment_bound_cannot_be_claimed_on_a_control_stream() {
        let attachment = StreamKind::AttachmentChunks.max_payload_len();
        let control = FrameCodec::new(StreamKind::Control);
        let declared = u32::try_from(attachment).expect("the attachment bound fits a u32");
        assert!(control.decode_length(declared.to_be_bytes()).is_err());
    }
}
