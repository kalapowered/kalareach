//! The core joined to the agent's pipes.

use std::sync::Arc;

use kr_transport::clock::ContinuousClock;
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};

use crate::acp::core::{Core, Event};
use crate::acp::frame::{Line, LineReader};

/// A [`Core`] with the agent's output to read lines from and its input to write frames to.
#[derive(Debug)]
pub struct Link<R, W> {
    reader: LineReader<R>,
    writer: W,
    core: Core,
    clock: Arc<dyn ContinuousClock>,
    done: bool,
    /// Frames taken from the core and not yet written, newline included.
    unwritten: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> Link<R, W> {
    /// Joins `core` to the pipes.
    pub fn new(reader: R, writer: W, core: Core, clock: Arc<dyn ContinuousClock>) -> Self {
        Self {
            reader: LineReader::new(reader),
            writer,
            core,
            clock,
            done: false,
            unwritten: Vec::new(),
        }
    }

    /// The core, for the operations a person's actions make. Call [`Link::flush`] after them.
    pub fn core(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Ends the agent when a step of the handshake has had its deadline. The caller calls it from
    /// its own timer, after it drops the wait of [`Link::next_event`] that held the link.
    pub fn expire(&mut self) {
        self.core.expire(self.clock.now());
    }

    /// Writes the frames the core has ready, one to a line.
    ///
    /// Cancel safe: a frame is written once and whole. What a dropped call did not write stays in
    /// the link, and the next call writes it first.
    ///
    /// # Errors
    ///
    /// Returns the error of the write.
    pub async fn flush(&mut self) -> std::io::Result<()> {
        for frame in self.core.take_frames() {
            self.unwritten.extend_from_slice(&frame);
            self.unwritten.push(b'\n');
        }
        while !self.unwritten.is_empty() {
            let written = self.writer.write(&self.unwritten).await?;
            if written == 0 {
                return Err(std::io::ErrorKind::WriteZero.into());
            }
            self.unwritten.drain(..written);
        }
        self.writer.flush().await
    }

    /// Reads until something happens. Returns none after the event that ends the agent.
    ///
    /// Cancel safe: a caller drops the wait to serve a timer or a person's action, and the next
    /// call loses no byte of the agent's output and no frame of the client's. Once the core has
    /// ended, no frame is written and the events it holds are given at once, so an agent that does
    /// not read its input cannot hold back the event that ends it.
    ///
    /// # Errors
    ///
    /// Returns the error of a read or a write.
    pub async fn next_event(&mut self) -> std::io::Result<Option<Event>> {
        loop {
            if !self.core.is_ended() {
                self.flush().await?;
            }
            if let Some(event) = self.core.next_event() {
                self.done |= matches!(event, Event::Ended(_));
                return Ok(Some(event));
            }
            if self.done {
                return Ok(None);
            }
            match self.reader.next().await? {
                Line::Frame(line) => self.core.receive(&line, self.clock.now()),
                Line::Oversized(prefix) => self.core.oversized(&prefix, self.clock.now()),
                Line::End => self.core.agent_output_ended(),
            }
        }
    }
}
