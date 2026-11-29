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
        }
    }

    /// The core, for the operations a person's actions make. Call [`Link::flush`] after them.
    pub fn core(&mut self) -> &mut Core {
        &mut self.core
    }

    /// Ends the agent when a step of the handshake has had its deadline. The caller calls it from
    /// its own timer.
    pub fn expire(&mut self) {
        self.core.expire(self.clock.now());
    }

    /// Writes the frames the core has ready, one to a line.
    ///
    /// # Errors
    ///
    /// Returns the error of the write.
    pub async fn flush(&mut self) -> std::io::Result<()> {
        for mut frame in self.core.take_frames() {
            frame.push(b'\n');
            self.writer.write_all(&frame).await?;
        }
        self.writer.flush().await
    }

    /// Reads until something happens. Returns none after the event that ends the agent.
    ///
    /// # Errors
    ///
    /// Returns the error of a read or a write.
    pub async fn next_event(&mut self) -> std::io::Result<Option<Event>> {
        loop {
            self.flush().await?;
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
