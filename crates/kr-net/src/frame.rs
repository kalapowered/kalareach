// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! `kr-wire`'s frames on iroh streams.

use iroh::endpoint::{ReadError, RecvStream, SendStream, WriteError};
use kr_wire::term::{self, Term};
use serde::{Serialize, de::DeserializeOwned};

/// Buffers that grew past this for one big frame are given back.
const KEEP_BUFFER: usize = 64 * 1024;

#[derive(Debug)]
pub enum FrameError {
    /// The stream or the connection broke.
    Lost,
    /// The other side announced a frame that is too big.
    TooBig,
    /// The bytes are not what was expected.
    Bad,
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            FrameError::Lost => "the connection was lost",
            FrameError::TooBig => "a message was too big",
            FrameError::Bad => "a message could not be read",
        })
    }
}

impl std::error::Error for FrameError {}

impl From<ReadError> for FrameError {
    fn from(_: ReadError) -> Self {
        FrameError::Lost
    }
}

impl From<WriteError> for FrameError {
    fn from(_: WriteError) -> Self {
        FrameError::Lost
    }
}

/// Sends one JSON frame. Not cancel safe: keep one task per stream for writing.
pub async fn send(to: &mut SendStream, value: &impl Serialize) -> Result<(), FrameError> {
    Ok(to.write_all(&kr_wire::frame(value)).await?)
}

/// Sends one terminal frame.
pub async fn send_term(to: &mut SendStream, frame: &Term) -> Result<(), FrameError> {
    Ok(to.write_all(&frame.encode()).await?)
}

/// Reads frames from a stream. Reading is cancel safe, so it can stand in a `select!`: what has
/// arrived of a frame stays here until the next call. It never reads past a frame, so whatever
/// follows one (the bytes of an upload) is still in the stream.
pub struct Frames {
    from: RecvStream,
    buf: Vec<u8>,
    filled: usize,
}

impl Frames {
    pub fn new(from: RecvStream) -> Frames {
        Frames { from, buf: Vec::new(), filled: 0 }
    }

    /// How much of the frame that is being read has arrived: a long frame on a slow link shows
    /// that the other side is there.
    pub fn arrived(&self) -> usize {
        self.filled
    }

    /// The stream itself. Only between frames.
    pub fn into_stream(self) -> RecvStream {
        self.from
    }

    /// The next JSON frame, or nothing when the other side has finished the stream.
    pub async fn next<T: DeserializeOwned>(&mut self) -> Result<Option<T>, FrameError> {
        self.next_within(kr_wire::MAX_FRAME).await
    }

    /// Like [`Frames::next`] with a smaller limit, for somebody who isn't trusted yet.
    pub async fn next_within<T: DeserializeOwned>(
        &mut self,
        max: usize,
    ) -> Result<Option<T>, FrameError> {
        if !self.fill(4).await? {
            return Ok(None);
        }
        let len = u32::from_be_bytes(self.buf[..4].try_into().expect("four bytes")) as usize;
        if len > max {
            return Err(FrameError::TooBig);
        }
        self.fill(4 + len).await?;
        let value = kr_wire::unframe(&self.buf[4..4 + len]);
        self.done();
        value.map(Some).map_err(|_| FrameError::Bad)
    }

    /// The next terminal frame, or nothing when the other side has finished the stream.
    pub async fn term(&mut self) -> Result<Option<Term>, FrameError> {
        if !self.fill(5).await? {
            return Ok(None);
        }
        let kind = self.buf[0];
        let len = u32::from_be_bytes(self.buf[1..5].try_into().expect("four bytes")) as usize;
        if len > term::MAX {
            return Err(FrameError::TooBig);
        }
        self.fill(5 + len).await?;
        let frame = Term::decode(kind, &self.buf[5..5 + len]);
        self.done();
        frame.map(Some).ok_or(FrameError::Bad)
    }

    /// Reads until `len` bytes of this frame are here. False if the stream ended before a frame.
    async fn fill(&mut self, len: usize) -> Result<bool, FrameError> {
        if self.buf.len() < len {
            self.buf.resize(len, 0);
        }
        while self.filled < len {
            match self.from.read(&mut self.buf[self.filled..len]).await? {
                Some(n) => self.filled += n,
                None if self.filled == 0 => return Ok(false),
                None => return Err(FrameError::Lost),
            }
        }
        Ok(true)
    }

    fn done(&mut self) {
        self.filled = 0;
        if self.buf.capacity() > KEEP_BUFFER {
            self.buf = Vec::new();
        }
    }
}
